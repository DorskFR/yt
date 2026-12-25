#[cfg(any(target_os = "macos", test))]
mod keychain;
mod markdown;

use anstyle::{AnsiColor, Style};
use anyhow::{bail, Context, Result};
use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::Shell;
use serde_json::{json, Value};
use std::io::{IsTerminal, Read};

const LIST_FIELDS: &str = "idReadable,summary,tags(name),customFields(name,value(name,login,text))";
const ISSUE_FIELDS: &str = "idReadable,summary,description,created,updated,reporter(login),tags(name),customFields(name,value(name,login,text))";
const COMMENT_FIELDS: &str =
    "id,author(login),created,text,deleted,visibility($type,permittedGroups(name),permittedUsers(login))";
const LINK_FIELDS: &str =
    "id,direction,linkType(name,sourceToTarget,targetToSource),issues(idReadable,summary)";
// --json field sets must carry entity `id`s so results can feed `yt write`.
const LIST_FIELDS_JSON: &str = "id,idReadable,summary,created,updated,reporter(id,login),tags(id,name),customFields(id,name,value(id,name,login,text))";
const ISSUE_FIELDS_JSON: &str = "id,idReadable,summary,description,created,updated,reporter(id,login),tags(id,name),customFields(id,name,value(id,name,login,text))";
const COMMENT_FIELDS_JSON: &str = "id,author(id,login),created,updated,text,deleted,visibility($type,permittedGroups(id,name),permittedUsers(id,login))";
const LINK_FIELDS_JSON: &str =
    "id,direction,linkType(id,name,sourceToTarget,targetToSource),issues(id,idReadable,summary)";
// Pull requests surface in the activity stream under PullRequestChangeCategory
// (the vcsChanges collection only holds bare commits for the GitHub integration).
// Each PullRequestChange carries a PullRequestState whose *id* is the enum value
// OPEN / MERGED / DECLINED — note `name` comes back null, so match on `id`.
const PR_ACTIVITY_FIELDS: &str = "added(state(id),url)";

#[derive(Parser)]
#[command(
    name = "yt",
    version,
    about = "Token-frugal YouTrack CLI (env: YOUTRACK_URL, YOUTRACK_API_TOKEN)"
)]
struct Cli {
    /// Use a named server from config (overrides YOUTRACK_URL/YOUTRACK_API_TOKEN)
    #[arg(long, global = true)]
    server: Option<String>,
    /// Suppress watcher notifications on `yt write issue …` calls by sending
    /// muteUpdateNotifications=true (also via YT_MUTE_NOTIFICATIONS=1; the flag
    /// wins). The server ignores it unless the token's user has the *Apply
    /// Commands Silently* permission.
    #[arg(long, global = true)]
    silent: bool,
    /// Machine-readable output: force colour off regardless of TTY and suppress
    /// the update-available notice (also via YT_AGENT=1; the flag wins)
    #[arg(long, global = true)]
    agent: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

// The command tree is split into two permission tiers so an access guard can
// gate the whole CLI with two stable prefixes (`yt read` / `yt write`) instead
// of enumerating every subcommand. New subcommands inherit the correct tier for
// free by landing under the right noun. Layout: tier -> noun -> verb.
#[derive(Subcommand)]
enum Cmd {
    /// Read-only operations (guard prefix: `yt read`)
    Read {
        /// Print the raw API JSON instead of the text format
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        cmd: ReadCmd,
    },
    /// State-mutating operations (guard prefix: `yt write`)
    Write {
        #[command(subcommand)]
        cmd: WriteCmd,
    },
    /// Print a shell completion script to stdout
    Completions {
        /// Target shell
        shell: Shell,
    },
}

#[derive(Subcommand)]
enum ReadCmd {
    /// Read issues (ls, show, attachments, comments, links, tags)
    Issue {
        #[command(subcommand)]
        cmd: ReadIssueCmd,
    },
    /// Read projects (ls, fields)
    Project {
        #[command(subcommand)]
        cmd: ReadProjectCmd,
    },
    /// Read users (ls, me)
    User {
        #[command(subcommand)]
        cmd: ReadUserCmd,
    },
    /// Read local server config
    Server {
        #[command(subcommand)]
        cmd: ReadServerCmd,
    },
    /// Print query syntax cheat sheet
    QueryHelp,
    /// Authenticated raw GET against any API path; prints JSON
    Api {
        /// Path relative to <base>/api/, e.g. issues/DEMO-1/comments, tags
        path: String,
        /// fields= parameter, e.g. id,name
        #[arg(long)]
        fields: Option<String>,
        /// Extra query param as key=value (repeatable)
        #[arg(long, value_name = "K=V")]
        query: Vec<String>,
        /// $top pagination
        #[arg(long, value_name = "N")]
        top: Option<usize>,
        /// $skip pagination
        #[arg(long, value_name = "N")]
        skip: Option<usize>,
        /// Fetch every page of a collection (conflicts with --top/--skip)
        #[arg(long, conflicts_with_all = ["top", "skip"])]
        all: bool,
    },
}

#[derive(Subcommand)]
enum ReadIssueCmd {
    /// Search issues, one line each: ID  STATE  PRIO  SUMMARY
    Ls {
        /// YouTrack query, e.g. "project: DEMO #Unresolved sort by: updated desc"
        query: String,
        /// Max results
        #[arg(short = 'n', long, default_value_t = 20, value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(1..))]
        limit: usize,
        /// Skip the first N results (next page: --skip <previous skip + n>)
        #[arg(long, value_name = "N", default_value_t = 0)]
        skip: usize,
        /// Include descriptions
        #[arg(long)]
        full: bool,
        /// Keep only issues referenced in a MERGED pull request (one extra API
        /// call per result row — opt-in; pair with -n to bound the fan-out)
        #[arg(long)]
        merged_pr: bool,
    },
    /// Show one issue
    Show {
        /// Issue id, e.g. DEMO-1
        id: String,
        /// Include comments
        #[arg(short, long)]
        comments: bool,
        /// Include linked pull requests (state, title, url)
        #[arg(long)]
        pr: bool,
    },
    /// Print an issue's web URL and open it in the default browser
    Open {
        /// Issue id, e.g. DEMO-1
        id: String,
        /// Print the URL without launching a browser
        #[arg(short = 'p', long)]
        print_only: bool,
    },
    /// List an issue's attachments; -o DIR downloads them
    Attachments {
        /// Issue id, e.g. DEMO-1
        id: String,
        /// Download all attachments to DIR (default: current directory)
        #[arg(short = 'o', long = "out")]
        out: Option<Option<String>>,
    },
    /// List an issue's comments
    Comments {
        /// Issue id, e.g. DEMO-1
        id: String,
    },
    /// List an issue's links to other issues, grouped by relation
    Links {
        /// Issue id, e.g. DEMO-1
        id: String,
    },
    /// List tags (one name per line)
    Tags,
}

#[derive(Subcommand)]
enum ReadProjectCmd {
    /// List projects (archived hidden unless --all)
    Ls {
        /// Include archived projects
        #[arg(long)]
        all: bool,
    },
    /// Show a project's custom fields and allowed values
    Fields {
        /// Project short name or name, e.g. DEMO
        project: String,
    },
}

#[derive(Subcommand)]
enum ReadUserCmd {
    /// Search users by name/login
    Ls {
        /// Name or login fragment to search for
        query: String,
        /// Max results
        #[arg(short = 'n', long, default_value_t = 10, value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(1..))]
        limit: usize,
        /// Skip the first N results (next page: --skip <previous skip + n>)
        #[arg(long, value_name = "N", default_value_t = 0)]
        skip: usize,
    },
    /// Show the authenticated user
    Me,
}

#[derive(Subcommand)]
enum ReadServerCmd {
    /// List configured servers (* marks the default)
    Ls,
}

#[derive(Subcommand)]
enum WriteCmd {
    /// Mutate issues (new, edit, attach, comment, comment-edit, comment-delete, comment-visibility, link, unlink, cmd, tag, untag)
    Issue {
        #[command(subcommand)]
        cmd: WriteIssueCmd,
    },
    /// Mutate projects (create, edit)
    Project {
        #[command(subcommand)]
        cmd: WriteProjectCmd,
    },
    /// Mutate local server config (default, auth)
    Server {
        #[command(subcommand)]
        cmd: WriteServerCmd,
    },
    /// Update yt to the latest release (downloads from GitHub, verifies sha256)
    Update {
        /// Reinstall the latest even if already up to date
        #[arg(short, long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum WriteIssueCmd {
    /// Create an issue; prints the new ID only
    New {
        /// Project short name or name, e.g. DEMO
        project: String,
        /// Issue summary (title; "-" reads stdin)
        #[arg(allow_hyphen_values = true)]
        summary: String,
        /// Description ("-" reads stdin)
        #[arg(short, long, allow_hyphen_values = true)]
        desc: Option<String>,
        /// Field assignment in command syntax, repeatable, e.g. -f "Priority Critical" -f "State In Progress" (field names vary by project — see `yt read project fields <PROJECT>`)
        #[arg(short, long)]
        field: Vec<String>,
    },
    /// Edit an issue's summary and/or description; prints the ID
    Edit {
        /// Issue id, e.g. DEMO-1
        id: String,
        /// New summary ("-" reads stdin)
        #[arg(short, long, allow_hyphen_values = true)]
        summary: Option<String>,
        /// New description ("-" reads stdin, "" clears it)
        #[arg(short, long, allow_hyphen_values = true)]
        desc: Option<String>,
    },
    /// Attach one or more files to an issue (or a comment with -c)
    Attach {
        /// Issue id, e.g. DEMO-1
        id: String,
        /// Files to upload (one or more)
        #[arg(required = true)]
        files: Vec<String>,
        /// Attach to a specific comment instead of the issue
        #[arg(short = 'c', long = "comment")]
        comment: Option<String>,
    },
    /// Add a comment (text arg, or stdin if omitted or "-")
    Comment {
        /// Issue id, e.g. DEMO-1
        id: String,
        /// Comment text (reads stdin when omitted or "-")
        #[arg(allow_hyphen_values = true)]
        text: Option<String>,
        /// Make the comment visible to everyone
        #[arg(long, conflicts_with_all = ["group", "user"])]
        public: bool,
        /// Restrict visibility to a group by name (repeatable, combinable with --user)
        #[arg(long)]
        group: Vec<String>,
        /// Restrict visibility to a user by login (repeatable, combinable with --group)
        #[arg(long)]
        user: Vec<String>,
    },
    /// Replace an existing comment's text (text arg, or stdin if omitted or "-")
    CommentEdit {
        /// Issue id, e.g. DEMO-1
        issue: String,
        /// Comment id as printed in parentheses by `yt read issue comments` (e.g. 4-123)
        comment_id: String,
        /// New comment text (reads stdin when omitted or "-")
        #[arg(allow_hyphen_values = true)]
        text: Option<String>,
    },
    /// Delete an existing comment (moves it to the trash; --permanent erases it)
    CommentDelete {
        /// Issue id, e.g. DEMO-1
        issue: String,
        /// Comment id as printed in parentheses by `yt read issue comments` (e.g. 4-123)
        comment_id: String,
        /// Erase the comment instead of trashing it; needs the "delete permanently" permission
        #[arg(long)]
        permanent: bool,
    },
    /// Change an existing comment's visibility; prints the resulting visibility
    #[command(group(clap::ArgGroup::new("vis").required(true).multiple(true)))]
    CommentVisibility {
        /// Issue id, e.g. DEMO-1
        issue: String,
        /// Comment id as printed in parentheses by `yt read issue comments` (e.g. 4-123)
        comment_id: String,
        /// Make the comment visible to everyone
        #[arg(long, group = "vis", conflicts_with_all = ["group", "user"])]
        public: bool,
        /// Restrict visibility to a group by name (repeatable, combinable with --user)
        #[arg(long, group = "vis")]
        group: Vec<String>,
        /// Restrict visibility to a user by login (repeatable, combinable with --group)
        #[arg(long, group = "vis")]
        user: Vec<String>,
    },
    /// Link two issues, e.g. yt write issue link YT-1 "relates to" YT-2 (run `yt read issue links <id>` for the phrases this server accepts)
    Link {
        /// Issue id, e.g. DEMO-1
        id: String,
        /// Relation phrase, e.g. "relates to", "depends on", "subtask of"
        phrase: String,
        /// Issue to link to, e.g. DEMO-2
        target: String,
    },
    /// Remove a link between two issues (same phrase as `yt write issue link`)
    Unlink {
        /// Issue id, e.g. DEMO-1
        id: String,
        /// Relation phrase used when the link was created, e.g. "relates to"
        phrase: String,
        /// Linked issue to detach, e.g. DEMO-2
        target: String,
    },
    /// Apply a YouTrack command to issues, e.g. yt write issue cmd "State Fixed assignee me" DEMO-1 DEMO-2
    #[allow(clippy::enum_variant_names)]
    Cmd {
        /// YouTrack command, e.g. "State Fixed assignee me"
        command: String,
        /// Issue ids, readable (DEMO-1) or internal (2-123)
        #[arg(required = true)]
        ids: Vec<String>,
        /// Comment to add alongside the command ("-" reads stdin)
        #[arg(short = 'm', long, allow_hyphen_values = true)]
        comment: Option<String>,
    },
    /// Add a tag (by name) to an issue
    Tag {
        /// Issue id, e.g. DEMO-1
        id: String,
        /// Tag name
        tag: String,
    },
    /// Remove a tag (by name) from an issue
    Untag {
        /// Issue id, e.g. DEMO-1
        id: String,
        /// Tag name
        tag: String,
    },
}

#[derive(Subcommand)]
enum WriteProjectCmd {
    /// Create a project (requires an admin token); prints SHORT  ID
    Create {
        /// Short name / key, e.g. DEMO
        short: String,
        /// Full project name
        name: String,
    },
    /// Edit a project (requires an admin token); prints SHORT  NAME
    #[command(group(clap::ArgGroup::new("change").required(true).multiple(true)))]
    Edit {
        /// Project short name or name, e.g. DEMO
        project: String,
        /// New full name
        #[arg(long, group = "change")]
        name: Option<String>,
        /// New description ("-" reads stdin, "" clears it)
        #[arg(long, group = "change")]
        description: Option<String>,
        /// New leader login
        #[arg(long, group = "change")]
        leader: Option<String>,
        /// Archive (true) or unarchive (false)
        #[arg(long, group = "change")]
        archived: Option<bool>,
    },
}

#[derive(Subcommand)]
enum WriteServerCmd {
    /// Save credentials to ~/.config/yt/config.json (YOUTRACK_URL/YOUTRACK_API_TOKEN win unless --server is given)
    Auth {
        /// YouTrack base URL, e.g. https://youtrack.example.com
        url: String,
        /// Permanent API token; omit or "-" to read it from stdin (hidden prompt on a terminal)
        token: Option<String>,
        /// Server name; defaults to "default" (warns if overwriting an existing default)
        name: Option<String>,
    },
    /// Set the default server
    Default {
        /// Server name
        name: String,
    },
}

fn config_path() -> std::path::PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))
        .unwrap_or_default()
        .join("yt/config.json")
}

/// A server's client certificate: PEM chain and key paths, or the label of a
/// macOS Keychain identity.
#[derive(Default, Clone, Debug, PartialEq)]
struct CertPaths {
    cert: Option<String>,
    key: Option<String>,
    identity: Option<String>,
}

/// On-disk config: {"default": "<name>", "servers": {"<name>": {"url","token",
/// "client_cert"?, "client_key"?, "client_identity"?}}}.
/// Transparently migrates the legacy {"url","token"} single-server shape.
#[derive(Default)]
struct Config {
    default: Option<String>,
    servers: std::collections::BTreeMap<String, (String, String)>,
    certs: std::collections::BTreeMap<String, CertPaths>,
}

impl Config {
    fn load() -> Result<Self> {
        Self::load_from(&config_path())
    }

    fn load_from(path: &std::path::Path) -> Result<Self> {
        let s = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let cfg: Value = serde_json::from_str(&s)
            .with_context(|| format!("invalid JSON in {}", path.display()))?;
        Ok(Self::from_value(&cfg))
    }

    /// Parse the on-disk JSON shape into a `Config`, transparently migrating the
    /// legacy single-server `{"url","token"}` layout. Pure: no IO.
    fn from_value(cfg: &Value) -> Self {
        let mut servers = std::collections::BTreeMap::new();
        let mut certs = std::collections::BTreeMap::new();
        if let Some(obj) = cfg["servers"].as_object() {
            for (name, v) in obj {
                if let (Some(u), Some(t)) = (v["url"].as_str(), v["token"].as_str()) {
                    servers.insert(name.clone(), (u.to_string(), t.to_string()));
                    let paths = CertPaths {
                        cert: v["client_cert"].as_str().map(String::from),
                        key: v["client_key"].as_str().map(String::from),
                        identity: v["client_identity"].as_str().map(String::from),
                    };
                    if paths != CertPaths::default() {
                        certs.insert(name.clone(), paths);
                    }
                }
            }
        } else if let (Some(u), Some(t)) = (cfg["url"].as_str(), cfg["token"].as_str()) {
            // legacy single-server config
            servers.insert("default".into(), (u.to_string(), t.to_string()));
        }
        let default = cfg["default"].as_str().map(String::from);
        Self {
            default,
            servers,
            certs,
        }
    }

    /// Pick a server name given an explicit `--server`, falling back to the
    /// configured default, then to the sole server if exactly one exists. Pure.
    fn select_server(&self, server: Option<&str>) -> Result<String> {
        match server {
            Some(s) => Ok(s.to_string()),
            None => self
                .default
                .clone()
                .or_else(|| {
                    // single configured server is unambiguous
                    (self.servers.len() == 1).then(|| self.servers.keys().next().unwrap().clone())
                })
                .context("no server selected: set a default with `yt write server default NAME`, pass --server, or set YOUTRACK_URL"),
        }
    }

    fn save(&self) -> Result<()> {
        self.save_to(&config_path())
    }

    /// Write via a 0600 temp file + rename so the token is never world-readable
    /// and a crash can't leave a truncated config.
    fn save_to(&self, path: &std::path::Path) -> Result<()> {
        use std::io::Write;
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        std::fs::create_dir_all(path.parent().context("no config dir")?)?;
        let servers: serde_json::Map<String, Value> = self
            .servers
            .iter()
            .map(|(name, (u, t))| {
                let mut v = json!({"url": u, "token": t});
                if let Some(p) = self.certs.get(name) {
                    if let Some(c) = &p.cert {
                        v["client_cert"] = json!(c);
                    }
                    if let Some(k) = &p.key {
                        v["client_key"] = json!(k);
                    }
                    if let Some(i) = &p.identity {
                        v["client_identity"] = json!(i);
                    }
                }
                (name.clone(), v)
            })
            .collect();
        let cfg = json!({"default": self.default, "servers": servers});
        let tmp = path.with_extension("json.tmp");
        let _ = std::fs::remove_file(&tmp);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        f.write_all(serde_json::to_string_pretty(&cfg)?.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path).with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    }
}

/// Build the base API URL from a configured/env YouTrack URL: strip trailing
/// slashes and append `/api` unless it is already present. Pure.
fn normalize_base(url: &str) -> String {
    let url = url.trim_end_matches('/');
    if url.ends_with("/api") {
        url.to_string()
    } else {
        format!("{url}/api")
    }
}

/// Percent-encode one URL path segment so a user-supplied id can never
/// address another resource. Unreserved characters pass through, so valid
/// ids (`DEMO-1`, `0-12`) are unchanged. Pure.
fn seg(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

struct Client {
    base: String,
    token: String,
    silent: bool,
    agent: ureq::Agent,
}

/// The client certificate and key paths to use: each env var wins over the
/// server's config entry; empty env values count as unset. Both or neither
/// must end up set. Pure.
fn client_cert_paths(
    env_cert: Option<String>,
    env_key: Option<String>,
    cfg: Option<&CertPaths>,
) -> Result<Option<(String, String)>> {
    let env_cert = env_cert.filter(|s| !s.is_empty());
    let env_key = env_key.filter(|s| !s.is_empty());
    let cert = env_cert.or_else(|| cfg.and_then(|p| p.cert.clone()));
    let key = env_key.or_else(|| cfg.and_then(|p| p.key.clone()));
    match (cert, key) {
        (Some(c), Some(k)) => Ok(Some((c, k))),
        (None, None) => Ok(None),
        (Some(_), None) => {
            bail!("a client certificate is set without a key: set client_key or YT_CLIENT_KEY")
        }
        (None, Some(_)) => {
            bail!("a client key is set without a certificate: set client_cert or YT_CLIENT_CERT")
        }
    }
}

#[derive(Debug, PartialEq)]
enum ClientAuth {
    Files(String, String),
    Keychain(String),
}

/// The client certificate to present: PEM files or a Keychain identity, each
/// env var winning over the server's config entry. Setting both kinds is an
/// error. Pure.
fn client_auth(
    env_cert: Option<String>,
    env_key: Option<String>,
    env_identity: Option<String>,
    cfg: Option<&CertPaths>,
) -> Result<Option<ClientAuth>> {
    let identity = env_identity
        .filter(|s| !s.is_empty())
        .or_else(|| cfg.and_then(|p| p.identity.clone()));
    match (identity, client_cert_paths(env_cert, env_key, cfg)?) {
        (Some(_), Some(_)) => bail!(
            "both a keychain identity and certificate files are set: keep client_identity (YT_CLIENT_IDENTITY) or client_cert and client_key (YT_CLIENT_CERT, YT_CLIENT_KEY), not both"
        ),
        (Some(i), None) => Ok(Some(ClientAuth::Keychain(i))),
        (None, Some((c, k))) => Ok(Some(ClientAuth::Files(c, k))),
        (None, None) => Ok(None),
    }
}

type ClientTls = (
    Option<ureq::tls::ClientCert>,
    Option<std::sync::Arc<rustls::crypto::CryptoProvider>>,
);

#[cfg(target_os = "macos")]
fn keychain_tls(name: &str) -> Result<ClientTls> {
    let (cert, provider) = keychain::client_tls(name)?;
    Ok((Some(cert), Some(provider)))
}

#[cfg(not(target_os = "macos"))]
fn keychain_tls(name: &str) -> Result<ClientTls> {
    bail!("client_identity '{name}' needs the macOS Keychain: on this system set client_cert and client_key instead")
}

/// Load a PEM certificate chain and the first PEM private key into a client
/// identity, naming the offending file on any failure.
fn load_client_cert(cert_path: &str, key_path: &str) -> Result<ureq::tls::ClientCert> {
    use ureq::tls::PemItem;
    let read = |path: &str, what: &str| {
        std::fs::read(path).with_context(|| format!("reading client {what} {path}"))
    };
    let cert_pem = read(cert_path, "certificate")?;
    let mut chain = Vec::new();
    for item in ureq::tls::parse_pem(&cert_pem) {
        if let PemItem::Certificate(c) =
            item.with_context(|| format!("invalid PEM in client certificate {cert_path}"))?
        {
            chain.push(c);
        }
    }
    if chain.is_empty() {
        bail!("no certificate found in client certificate {cert_path}");
    }
    let key_pem = read(key_path, "key")?;
    let mut key = None;
    for item in ureq::tls::parse_pem(&key_pem) {
        if let PemItem::PrivateKey(k) =
            item.with_context(|| format!("invalid PEM in client key {key_path}"))?
        {
            key = Some(k);
            break;
        }
    }
    let key = key.with_context(|| format!("no private key found in client key {key_path}"))?;
    Ok(ureq::tls::ClientCert::new_with_certs(&chain, key))
}

/// A hint for a transport error that is a TLS alert about the client
/// certificate. Pure.
fn tls_hint(err: &str) -> Option<&'static str> {
    if err.contains("CertificateRequired") || err.contains("certificate required") {
        Some("hint: the server requires a TLS client certificate: set client_cert and client_key (or client_identity, a macOS Keychain identity) for this server in config.json, or YT_CLIENT_CERT and YT_CLIENT_KEY (YT_CLIENT_IDENTITY)")
    } else if [
        "BadCertificate",
        "UnknownCA",
        "CertificateUnknown",
        "CertificateExpired",
        "CertificateRevoked",
        "UnsupportedCertificate",
    ]
    .iter()
    .any(|a| err.contains(&format!("received fatal alert: {a}")))
    {
        Some("hint: the server rejected the TLS client certificate")
    } else {
        None
    }
}

/// An HTTP agent. HTTP error statuses are returned as responses so the
/// server's error body can be reported; proxies are not read from the
/// environment. The client certificate, if any, is presented on request.
const API_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
const FILE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15 * 60);

fn timeout_message(t: ureq::Timeout) -> String {
    let limit = match t {
        ureq::Timeout::SendBody | ureq::Timeout::RecvBody => "the transfer limit",
        ureq::Timeout::Connect => "30s",
        _ => "60s",
    };
    format!(
        "timed out after {limit} waiting for the server ({t}); a write may still have been applied, check before retrying"
    )
}

fn transport_error(e: ureq::Error) -> anyhow::Error {
    match e {
        ureq::Error::Timeout(t) => anyhow::anyhow!(timeout_message(t)),
        e => {
            let msg = e.to_string();
            match tls_hint(&msg) {
                Some(h) => anyhow::anyhow!("{msg}\n{h}"),
                None => anyhow::anyhow!(msg),
            }
        }
    }
}

fn http_agent(
    client_cert: Option<ureq::tls::ClientCert>,
    provider: Option<std::sync::Arc<rustls::crypto::CryptoProvider>>,
) -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .client_cert(client_cert);
    let tls = match provider {
        Some(p) => tls.unversioned_rustls_crypto_provider(p),
        None => tls,
    };
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .max_redirects(5)
        .timeout_connect(Some(std::time::Duration::from_secs(30)))
        .timeout_send_request(Some(API_TIMEOUT))
        .timeout_send_body(Some(API_TIMEOUT))
        .timeout_recv_response(Some(API_TIMEOUT))
        .timeout_recv_body(Some(API_TIMEOUT))
        .tls_config(tls.build())
        .build()
        .new_agent()
}

/// Query pairs for an API request: the caller's params plus the mute flag on
/// mutating methods when silent. Pure.
fn query_params<'a>(
    silent: bool,
    method: &str,
    params: &[(&'a str, &'a str)],
) -> Vec<(&'a str, &'a str)> {
    let mut p = params.to_vec();
    if silent && matches!(method, "POST" | "PUT" | "DELETE") {
        p.push(("muteUpdateNotifications", "true"));
    }
    p
}

/// Whether mutating writes should suppress notifications. The `--silent` flag
/// wins; otherwise YT_MUTE_NOTIFICATIONS enables it when set to "1" or "true".
/// Pure.
fn mute_notifications(flag: bool, env: Option<&str>) -> bool {
    flag || matches!(env, Some("1") | Some("true"))
}

/// Whether output must stay machine-stable. The `--agent` flag wins; otherwise
/// YT_AGENT enables it when set to "1" or "true". Pure.
fn agent_mode(flag: bool, env: Option<&str>) -> bool {
    flag || matches!(env, Some("1") | Some("true"))
}

static AGENT_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn agent_enabled() -> bool {
    AGENT_MODE.load(std::sync::atomic::Ordering::Relaxed)
}

fn set_agent_mode(on: bool) {
    AGENT_MODE.store(on, std::sync::atomic::Ordering::Relaxed);
    if on {
        anstream::ColorChoice::Never.write_global();
    }
}

/// Warning for a half-set env pair: the vars only apply together, so one on
/// its own is almost certainly a mistake. Pure.
fn half_env_warning(has_url: bool, has_token: bool) -> Option<String> {
    let missing = match (has_url, has_token) {
        (true, false) => "YOUTRACK_API_TOKEN",
        (false, true) => "YOUTRACK_URL",
        _ => return None,
    };
    Some(format!(
        "warning: {missing} is not set; YOUTRACK_URL and YOUTRACK_API_TOKEN are only used together, falling back to the configured server"
    ))
}

impl Client {
    fn resolve(server: Option<&str>, silent: bool) -> Result<Self> {
        let env_url = std::env::var("YOUTRACK_URL").ok();
        let env_token = std::env::var("YOUTRACK_API_TOKEN").ok();
        if let Some(w) = half_env_warning(env_url.is_some(), env_token.is_some()) {
            eprintln!("{w}");
        }
        let (url, token, cfg_certs) = match (env_url, env_token) {
            // both env vars present (and no explicit --server): use them directly
            (Some(u), Some(t)) if server.is_none() => (u, t, None),
            _ => {
                let cfg = Config::load()?;
                let name = cfg.select_server(server)?;
                let (u, t) = cfg.servers.get(&name).with_context(|| {
                    format!("no server named '{name}': run `yt write server auth URL TOKEN {name}`")
                })?;
                (u.clone(), t.clone(), cfg.certs.get(&name).cloned())
            }
        };
        let (client_cert, provider) = match client_auth(
            std::env::var("YT_CLIENT_CERT").ok(),
            std::env::var("YT_CLIENT_KEY").ok(),
            std::env::var("YT_CLIENT_IDENTITY").ok(),
            cfg_certs.as_ref(),
        )? {
            Some(ClientAuth::Files(c, k)) => (Some(load_client_cert(&c, &k)?), None),
            Some(ClientAuth::Keychain(name)) => keychain_tls(&name)?,
            None => (None, None),
        };
        Ok(Self::new(url, token, silent, (client_cert, provider)))
    }

    fn new(url: String, token: String, silent: bool, (client_cert, provider): ClientTls) -> Self {
        Self {
            base: normalize_base(&url),
            token,
            silent,
            agent: http_agent(client_cert, provider),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{}", self.base, path)
    }

    fn prepare<B>(
        &self,
        method: &str,
        mut r: ureq::RequestBuilder<B>,
        params: &[(&str, &str)],
    ) -> ureq::RequestBuilder<B> {
        r = r
            .header("Authorization", format!("Bearer {}", self.token))
            .header("Accept", "application/json");
        for (k, v) in query_params(self.silent, method, params) {
            r = r.query(k, v);
        }
        r
    }

    fn get(&self, path: &str, params: &[(&str, &str)]) -> Result<Value> {
        read(
            self.prepare("GET", self.agent.get(self.url(path)), params)
                .call(),
        )
    }

    /// GET every page of a collection. Without `$top` YouTrack silently
    /// returns only its default page (42 items).
    fn get_all(&self, path: &str, params: &[(&str, &str)]) -> Result<Value> {
        paginate(PAGE_SIZE, |top, skip| {
            let (top, skip) = (top.to_string(), skip.to_string());
            let mut p = params.to_vec();
            p.push(("$top", &top));
            p.push(("$skip", &skip));
            self.get(path, &p)
        })
        .map(Value::Array)
    }

    fn post(&self, path: &str, params: &[(&str, &str)], body: Value) -> Result<Value> {
        read(
            self.prepare("POST", self.agent.post(self.url(path)), params)
                .send_json(body),
        )
    }

    fn delete(&self, path: &str) -> Result<Value> {
        read(
            self.prepare("DELETE", self.agent.delete(self.url(path)), &[])
                .call(),
        )
    }

    /// Host root (base minus the trailing `/api`), for building web/file URLs.
    fn host(&self) -> &str {
        self.base.strip_suffix("/api").unwrap_or(&self.base)
    }

    /// Scheme + host origin (no path), e.g. https://yt.example.com. The base may
    /// carry a path prefix (e.g. .../youtrack/api); attachment `url` fields are
    /// relative to the domain root and already include that prefix.
    fn origin(&self) -> &str {
        let after_scheme = self.base.find("://").map_or(0, |i| i + 3);
        match self.base[after_scheme..].find('/') {
            Some(slash) => &self.base[..after_scheme + slash],
            None => &self.base,
        }
    }

    /// Browser URL for an issue, e.g. https://yt.example.com/issue/YT-1.
    fn web_url(&self, id: &str) -> String {
        format!("{}/issue/{}", self.host(), seg(id))
    }

    /// Fetch raw bytes from a root-relative URL (the attachment `url` field is
    /// relative to the domain origin and already includes any path prefix, e.g.
    /// "/youtrack/api/files/..."), with the auth header.
    fn get_bytes(&self, rel_url: &str) -> Result<Vec<u8>> {
        let url = format!("{}{rel_url}", self.origin());
        let res = self
            .agent
            .get(&url)
            .header("Authorization", format!("Bearer {}", self.token))
            .config()
            .timeout_recv_body(Some(FILE_TIMEOUT))
            .build()
            .call();
        check(res)?
            .into_body()
            .with_config()
            .limit(u64::MAX)
            .read_to_vec()
            .map_err(transport_error)
    }

    /// POST a single file as multipart/form-data (field name `file`) to a
    /// server-relative API path. ureq has no multipart support, so we build the
    /// body by hand.
    fn post_file(&self, path: &str, params: &[(&str, &str)], file: &str) -> Result<Value> {
        let p = std::path::Path::new(file);
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .with_context(|| format!("bad file name: {file}"))?;
        let data = std::fs::read(p).with_context(|| format!("cannot read {file}"))?;
        let ctype = content_type(name);
        let boundary = format!("----ytboundary{:x}", data.len().wrapping_mul(2_654_435_761));
        let mut body = Vec::new();
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!(
                "Content-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\n\
                 Content-Type: {ctype}\r\n\r\n",
                header_quote(name)
            )
            .as_bytes(),
        );
        body.extend_from_slice(&data);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let res = self
            .prepare("POST", self.agent.post(self.url(path)), params)
            .content_type(format!("multipart/form-data; boundary={boundary}"))
            .config()
            .timeout_send_body(Some(FILE_TIMEOUT))
            .build()
            .send(&body[..]);
        read(res)
    }
}

/// Infer a content-type from a file extension for common image types.
fn header_quote(name: &str) -> String {
    name.chars()
        .filter(|c| *c != '\r' && *c != '\n')
        .flat_map(|c| match c {
            '"' | '\\' => vec!['\\', c],
            c => vec![c],
        })
        .collect()
}

/// Keep same-named attachments from overwriting each other in one download:
/// later duplicates get the attachment id before the extension. Pure.
fn unique_file_name(
    name: String,
    id: &str,
    used: &mut std::collections::HashSet<String>,
) -> String {
    if used.insert(name.clone()) {
        return name;
    }
    let alt = id_suffixed(&name, id);
    used.insert(alt.clone());
    alt
}

fn id_suffixed(name: &str, id: &str) -> String {
    let p = std::path::Path::new(name);
    match (
        p.file_stem().and_then(|s| s.to_str()),
        p.extension().and_then(|e| e.to_str()),
    ) {
        (Some(stem), Some(ext)) => format!("{stem}-{id}.{ext}"),
        _ => format!("{name}-{id}"),
    }
}

/// Create `name` in `dir` without ever replacing an existing file: if it is
/// taken, try the id-suffixed form; `None` when both already exist.
fn create_new_file(
    dir: &std::path::Path,
    name: &str,
    id: &str,
) -> Result<Option<(std::fs::File, std::path::PathBuf)>> {
    let alt = id_suffixed(name, id);
    let candidates = if alt == name {
        vec![name]
    } else {
        vec![name, alt.as_str()]
    };
    for n in candidates {
        let path = dir.join(n);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(f) => return Ok(Some((f, path))),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("cannot create {}", path.display())),
        }
    }
    Ok(None)
}

fn display_unsafe(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t')
        || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Make server-sourced text safe to print on a terminal: control characters
/// (except newline and tab) and bidi overrides become visible `\x..`/`\u{..}`
/// escapes; a CR that ends a CRLF line is dropped. Pure.
fn sanitize_display(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.chars().any(display_unsafe) {
        return s.into();
    }
    let mut out = String::with_capacity(s.len() + 8);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' && chars.peek() == Some(&'\n') {
            continue;
        }
        if !display_unsafe(c) {
            out.push(c);
        } else if (c as u32) < 0x100 {
            out.push_str(&format!("\\x{:02x}", c as u32));
        } else {
            out.push_str(&format!("\\u{{{:x}}}", c as u32));
        }
    }
    out.into()
}

/// `sanitize_display` applied to every string in a JSON value, for the text
/// renderers. `--json` output never goes through this.
fn display_safe(mut v: Value) -> Value {
    fn walk(v: &mut Value) {
        match v {
            Value::String(s) => {
                if let std::borrow::Cow::Owned(clean) = sanitize_display(s) {
                    *s = clean;
                }
            }
            Value::Array(a) => a.iter_mut().for_each(walk),
            Value::Object(o) => o.values_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut v);
    v
}

fn safe_file_name(name: &str, fallback: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    if base.is_empty()
        || base == "."
        || base == ".."
        || base.chars().any(|c| c.is_control() || display_unsafe(c))
    {
        format!("attachment-{fallback}")
    } else if base.starts_with('.') {
        format!("_{base}")
    } else {
        base.to_string()
    }
}

fn content_type(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

type HttpResponse = ureq::http::Response<ureq::Body>;

/// The server's error message for an HTTP error body: YouTrack's
/// `error_description`/`error` when the body is JSON, the raw body otherwise. Pure.
fn http_error_message(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            let d = v["error_description"].as_str().or(v["error"].as_str())?;
            Some(d.to_string())
        })
        .unwrap_or_else(|| body.to_string())
}

/// Turn transport failures and 4xx/5xx statuses into errors, keeping the
/// server's message. Anything else is handed back for reading.
fn check(res: Result<HttpResponse, ureq::Error>) -> Result<HttpResponse> {
    let mut r = res.map_err(transport_error)?;
    let code = r.status().as_u16();
    if code >= 400 {
        let body = r.body_mut().read_to_string().unwrap_or_default();
        bail!("HTTP {code}: {}", http_error_message(&body))
    }
    Ok(r)
}

fn read(res: Result<HttpResponse, ureq::Error>) -> Result<Value> {
    let s = check(res)?
        .body_mut()
        .read_to_string()
        .map_err(transport_error)?;
    Ok(if s.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&s)?
    })
}

/// Epoch millis -> YYYY-MM-DD in UTC (civil-from-days, Hinnant).
fn date(v: &Value) -> String {
    let Some(ms) = v.as_i64() else {
        return "-".into();
    };
    let z = ms / 86_400_000 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Epoch millis of an instant -> YYYY-MM-DD in the machine's time zone.
fn local_date(v: &Value) -> String {
    #[cfg(unix)]
    if let Some(ms) = v.as_i64() {
        let secs = ms.div_euclid(1000);
        let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
        // SAFETY: both pointers are valid for the duration of the call.
        if !unsafe { libc::localtime_r(&secs, tm.as_mut_ptr()) }.is_null() {
            // SAFETY: localtime_r succeeded, so it filled `tm`.
            let tm = unsafe { tm.assume_init() };
            return format!(
                "{:04}-{:02}-{:02}",
                tm.tm_year + 1900,
                tm.tm_mon + 1,
                tm.tm_mday
            );
        }
    }
    date(v)
}

/// Render a custom field value compactly; None when empty.
fn cf_value(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::Array(a) => {
            let parts: Vec<_> = a.iter().filter_map(cf_value).collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(","))
            }
        }
        Value::Object(o) => o
            .get("login")
            .or(o.get("name"))
            .or(o.get("text"))
            .and_then(Value::as_str)
            .map(String::from),
        // date custom fields come back as epoch millis of a UTC day
        Value::Number(n) if n.as_i64().is_some_and(|x| x > 100_000_000_000) => Some(date(v)),
        other => Some(other.to_string()),
    }
}

fn tag_names(i: &Value) -> Vec<&str> {
    i["tags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["name"].as_str())
        .filter(|n| !n.is_empty())
        .collect()
}

fn cf_get(issue: &Value, name: &str) -> Option<String> {
    issue["customFields"]
        .as_array()?
        .iter()
        .find(|f| {
            f["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        })
        .and_then(|f| cf_value(&f["value"]))
}

// --- output styling -------------------------------------------------------
// Styles are emitted via anstream macros, which strip ANSI when stdout is not
// a TTY and honor NO_COLOR / CLICOLOR — so piped/agent output stays plain.

/// Issue IDs: bold cyan.
fn id_style() -> Style {
    Style::new().bold().fg_color(Some(AnsiColor::Cyan.into()))
}

fn is_resolved(state: &str) -> bool {
    let l = state.to_ascii_lowercase();
    [
        "done", "fixed", "resolved", "verified", "closed", "complete",
    ]
    .iter()
    .any(|k| l.contains(k))
}

/// State: dim green once resolved, yellow while open, bold yellow in progress.
fn state_style(s: &str) -> Style {
    let l = s.to_ascii_lowercase();
    if is_resolved(s) {
        Style::new()
            .dimmed()
            .fg_color(Some(AnsiColor::Green.into()))
    } else if l.contains("progress") || l.contains("review") {
        Style::new().bold().fg_color(Some(AnsiColor::Yellow.into()))
    } else if ["open", "new", "backlog", "reopen", "to do", "wait"]
        .iter()
        .any(|k| l.contains(k))
    {
        Style::new().fg_color(Some(AnsiColor::Yellow.into()))
    } else {
        Style::new()
    }
}

/// Priority: red (bold for critical), dim for minor, plain otherwise.
fn prio_style(s: &str) -> Style {
    let l = s.to_ascii_lowercase();
    if l.contains("critical") || l.contains("show") || l.contains("blocker") {
        Style::new().bold().fg_color(Some(AnsiColor::Red.into()))
    } else if l.contains("major") || l.contains("urgent") {
        Style::new().fg_color(Some(AnsiColor::Red.into()))
    } else if l.contains("minor") {
        Style::new().dimmed()
    } else {
        Style::new()
    }
}

const UNASSIGNED: &str = "-";

/// Markdown is rendered only when stdout gets colour: `--agent`, `NO_COLOR`
/// and pipes keep the raw source.
fn render_text(text: &str) -> String {
    if anstream::AutoStream::choice(&std::io::stdout()) == anstream::ColorChoice::Never {
        text.to_string()
    } else {
        markdown::render(text)
    }
}

/// Style set for the human-readable output. `plain()` is what `--agent` and the
/// render tests use; `rich()` drives an interactive terminal.
struct Theme {
    rich: bool,
    id: Style,
    key: Style,
    heading: Style,
    assignee: Style,
    tag: Style,
    url: Style,
    muted: Style,
}

impl Theme {
    fn plain() -> Self {
        Self {
            rich: false,
            id: Style::new(),
            key: Style::new(),
            heading: Style::new(),
            assignee: Style::new(),
            tag: Style::new(),
            url: Style::new(),
            muted: Style::new(),
        }
    }

    fn rich() -> Self {
        Self {
            rich: true,
            id: id_style(),
            key: Style::new().dimmed(),
            heading: Style::new().bold(),
            assignee: Style::new().fg_color(Some(AnsiColor::Magenta.into())),
            tag: Style::new().fg_color(Some(AnsiColor::Blue.into())),
            url: Style::new()
                .underline()
                .fg_color(Some(AnsiColor::Blue.into())),
            muted: Style::new().dimmed(),
        }
    }

    fn detect() -> Self {
        if agent_enabled() {
            Self::plain()
        } else {
            Self::rich()
        }
    }

    fn state(&self, s: &str) -> Style {
        if self.rich {
            state_style(s)
        } else {
            Style::new()
        }
    }

    fn prio(&self, s: &str) -> Style {
        if self.rich {
            prio_style(s)
        } else {
            Style::new()
        }
    }

    fn who(&self, s: &str) -> Style {
        if s == UNASSIGNED {
            self.muted
        } else {
            self.assignee
        }
    }

    fn meta_value(&self, key: &str, value: &str) -> Style {
        match key.to_ascii_lowercase().as_str() {
            "state" => self.state(value),
            "priority" => self.prio(value),
            "assignee" => self.who(if value == UNASSIGNED {
                UNASSIGNED
            } else {
                value
            }),
            "tags" => self.tag,
            _ => Style::new(),
        }
    }
}

fn pad(s: &str, width: usize) -> String {
    " ".repeat(width.saturating_sub(s.chars().count()))
}

fn ls_cells(i: &Value) -> [String; 4] {
    [
        i["idReadable"].as_str().unwrap_or("?").to_string(),
        cf_get(i, "State").unwrap_or_else(|| UNASSIGNED.into()),
        cf_get(i, "Priority").unwrap_or_else(|| UNASSIGNED.into()),
        cf_get(i, "Assignee").map_or_else(|| UNASSIGNED.into(), |a| format!("@{a}")),
    ]
}

fn ls_widths(rows: &[[String; 4]]) -> [usize; 4] {
    let mut w = [0usize; 4];
    for cells in rows {
        for (slot, c) in w.iter_mut().zip(cells) {
            *slot = (*slot).max(c.chars().count());
        }
    }
    w
}

/// One `ls` row: `ID  STATE  PRIO  @ASSIGNEE  summary #tags`, columns padded to
/// `w` so the summary starts at the same offset on every line.
fn ls_line(i: &Value, cells: &[String; 4], w: &[usize; 4], t: &Theme) -> String {
    let [id, state, prio, who] = cells;
    let (ids, ss, ps, ws) = (t.id, t.state(state), t.prio(prio), t.who(who));
    let mut line = format!(
        "{ids}{id}{ids:#}{}  {ss}{state}{ss:#}{}  {ps}{prio}{ps:#}{}  {ws}{who}{ws:#}{}  {}",
        pad(id, w[0]),
        pad(state, w[1]),
        pad(prio, w[2]),
        pad(who, w[3]),
        i["summary"].as_str().unwrap_or("")
    );
    let tg = t.tag;
    for n in tag_names(i) {
        line.push_str(&format!(" {tg}#{n}{tg:#}"));
    }
    line.trim_end().to_string()
}

/// `show` meta as key/value pairs. Assignee is always emitted when the project
/// carries the field, so "nobody assigned" reads differently from "no such field".
fn meta_pairs(i: &Value) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = i["customFields"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let name = f["name"].as_str()?;
            match cf_value(&f["value"]) {
                Some(v) => Some((name.to_string(), v)),
                None if name.eq_ignore_ascii_case("assignee") => {
                    Some((name.to_string(), UNASSIGNED.into()))
                }
                None => None,
            }
        })
        .collect();
    pairs.push(("created".into(), local_date(&i["created"])));
    pairs.push(("updated".into(), local_date(&i["updated"])));
    if let Some(r) = i["reporter"]["login"].as_str() {
        pairs.push(("by".into(), r.into()));
    }
    let tags = tag_names(i);
    if !tags.is_empty() {
        pairs.push(("tags".into(), tags.join(",")));
    }
    pairs
}

fn meta_line(pairs: &[(String, String)], t: &Theme) -> String {
    pairs
        .iter()
        .map(|(k, v)| {
            let (ks, vs) = (t.key, t.meta_value(k, v));
            format!("{ks}{k}:{ks:#}{vs}{v}{vs:#}")
        })
        .collect::<Vec<_>>()
        .join("  ")
}

fn print_json(v: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

const PAGE_SIZE: usize = 200;

/// Fetch pages of `page` items via `fetch(top, skip)` until a short page, or an
/// oversized one (the server ignored `$top` and returned everything).
fn paginate(
    page: usize,
    mut fetch: impl FnMut(usize, usize) -> Result<Value>,
) -> Result<Vec<Value>> {
    let mut all = Vec::new();
    loop {
        let v = fetch(page, all.len())?;
        let items = match v {
            Value::Array(a) => a,
            other => bail!("expected a JSON array, got: {other}"),
        };
        let n = items.len();
        all.extend(items);
        if n != page {
            return Ok(all);
        }
    }
}

const YT_DEFAULT_PAGE: usize = 42;

/// Warn when a raw `read api` array is exactly one page long: it may be truncated.
fn api_page_hint(v: &Value, all: bool, top: Option<usize>) -> Option<String> {
    let n = v.as_array()?.len();
    let page = top.unwrap_or(YT_DEFAULT_PAGE);
    (!all && n > 0 && n == page)
        .then(|| format!("# {n} items = one full page; more may exist: use --all or --top/--skip"))
}

fn limit_hint(limit: usize, skip: usize) -> String {
    format!(
        "# limit {limit} reached; next page: --skip {}, or raise -n",
        skip + limit
    )
}

fn visible_projects(projects: &Value, all: bool) -> Vec<Value> {
    projects
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| all || p["archived"].as_bool() != Some(true))
        .cloned()
        .collect()
}

fn project_edit_body(
    name: Option<&str>,
    description: Option<&str>,
    leader_id: Option<&str>,
    archived: Option<bool>,
) -> Option<Value> {
    let mut body = serde_json::Map::new();
    if let Some(v) = name {
        body.insert("name".into(), json!(v));
    }
    if let Some(v) = description {
        body.insert("description".into(), json!(v));
    }
    if let Some(v) = leader_id {
        body.insert("leader".into(), json!({"id": v}));
    }
    if let Some(v) = archived {
        body.insert("archived".into(), json!(v));
    }
    (!body.is_empty()).then_some(Value::Object(body))
}

fn project_line(p: &Value) -> String {
    format!(
        "{}  {}",
        p["shortName"].as_str().unwrap_or("?"),
        p["name"].as_str().unwrap_or("")
    )
}

/// The API token from the argument, or from stdin when it is omitted or "-":
/// a hidden prompt on a terminal, the whole input otherwise.
fn read_token(arg: Option<&str>) -> Result<String> {
    let raw = match arg {
        Some(t) if t != "-" => t.to_string(),
        _ if std::io::stdin().is_terminal() => {
            eprint!("token: ");
            let echo = EchoOff::new();
            let mut s = String::new();
            let r = std::io::stdin().read_line(&mut s);
            drop(echo);
            eprintln!();
            r.context("reading token")?;
            s
        }
        _ => stdin_text()?,
    };
    let token = raw.trim().to_string();
    if token.is_empty() {
        bail!("no token given (pass it as TOKEN or on stdin)");
    }
    Ok(token)
}

/// Turns terminal echo off on stdin until dropped.
struct EchoOff(#[cfg(unix)] Option<libc::termios>);

impl EchoOff {
    #[cfg(unix)]
    fn new() -> Self {
        let mut t = std::mem::MaybeUninit::<libc::termios>::uninit();
        // SAFETY: tcgetattr fills `t` on success; it is only read when it returned 0.
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, t.as_mut_ptr()) } != 0 {
            return Self(None);
        }
        // SAFETY: initialised by the successful tcgetattr above.
        let orig = unsafe { t.assume_init() };
        let mut quiet = orig;
        quiet.c_lflag &= !libc::ECHO;
        // SAFETY: valid termios for the stdin fd.
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &quiet) };
        Self(Some(orig))
    }

    #[cfg(not(unix))]
    fn new() -> Self {
        Self()
    }
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(orig) = self.0 {
            // SAFETY: restores the attributes read in `new`.
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &orig) };
        }
    }
}

fn stdin_text() -> Result<String> {
    let mut s = String::new();
    std::io::stdin().read_to_string(&mut s)?;
    Ok(s.trim_end().to_string())
}

/// A text argument, read from stdin when it is "-". Nothing on stdin is an error:
/// a failed pipe must not blank a text.
fn text_arg(arg: String) -> Result<String> {
    if arg != "-" {
        return Ok(arg);
    }
    let text = stdin_text()?;
    if text.is_empty() {
        bail!("no text on stdin; nothing was written");
    }
    Ok(text)
}

fn resolve_project(c: &Client, key: &str) -> Result<(String, String)> {
    let projects = c.get_all("admin/projects", &[("fields", "id,shortName,name")])?;
    pick_project(&projects, key)
}

/// The project `key` names: an exact short name, then a case-insensitive short
/// name, then a case-insensitive name. Several hits at that level are an error. Pure.
fn pick_project(projects: &Value, key: &str) -> Result<(String, String)> {
    let all: Vec<&Value> = projects.as_array().into_iter().flatten().collect();
    let field = |p: &Value, k: &str| p[k].as_str().unwrap_or_default().to_string();
    let levels: [&dyn Fn(&Value) -> bool; 3] = [
        &|p| field(p, "shortName") == key,
        &|p| field(p, "shortName").eq_ignore_ascii_case(key),
        &|p| field(p, "name").eq_ignore_ascii_case(key),
    ];
    for matches in levels {
        let hits: Vec<&Value> = all.iter().copied().filter(|p| matches(p)).collect();
        match hits.as_slice() {
            [] => continue,
            [p] => {
                return Ok((
                    field(p, "id"),
                    p["shortName"].as_str().unwrap_or(key).to_string(),
                ))
            }
            many => bail!(
                "project '{key}' is ambiguous: {}",
                many.iter()
                    .map(|p| format!("{} ({})", field(p, "shortName"), field(p, "name")))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
    bail!("project not found: {key}")
}

/// Build one `customFields` entry for the create body from a field name, the
/// concrete `IssueCustomField` `$type` (e.g. `SingleEnumIssueCustomField`,
/// `StateIssueCustomField`, `PeriodIssueCustomField`), and the raw value text.
/// Returns `None` for types we can't represent from a plain string (dates, or
/// anything unrecognized) so the caller can fall back to the command endpoint.
fn issue_cf_entry(name: &str, cf_type: &str, raw: &str) -> Option<Value> {
    let val = raw.trim();
    if val.is_empty() {
        return None;
    }
    let multi = cf_type.starts_with("Multi");
    // Command syntax the native body can't express: braced multi-word values,
    // keywords such as `Unassigned`, and several values for a multi field.
    if val.contains(['{', '}'])
        || val == "-"
        || ["unassigned", "none", "me"]
            .iter()
            .any(|k| val.eq_ignore_ascii_case(k))
        || (multi && val.contains(char::is_whitespace))
    {
        return None;
    }
    // Bundle/user/owned/version/build/group fields carry an object value; multi
    // variants wrap it in an array. `wrap` applies that shape once we pick the key.
    let wrap = |one: Value| if multi { json!([one]) } else { one };
    let value = match cf_type {
        "SingleEnumIssueCustomField"
        | "MultiEnumIssueCustomField"
        | "SingleOwnedIssueCustomField"
        | "MultiOwnedIssueCustomField"
        | "SingleVersionIssueCustomField"
        | "MultiVersionIssueCustomField"
        | "SingleBuildIssueCustomField"
        | "MultiBuildIssueCustomField"
        | "SingleGroupIssueCustomField"
        | "MultiGroupIssueCustomField" => wrap(json!({"name": val})),
        "StateIssueCustomField" | "StateMachineIssueCustomField" => json!({"name": val}),
        "SingleUserIssueCustomField" | "MultiUserIssueCustomField" => wrap(json!({"login": val})),
        "TextIssueCustomField" => json!({"text": val}),
        "PeriodIssueCustomField" => json!({"presentation": val}),
        // integer / float / string all use SimpleIssueCustomField; infer the JSON
        // scalar so numeric fields don't get a string value the server rejects.
        "SimpleIssueCustomField" => {
            if let Ok(i) = val.parse::<i64>() {
                json!(i)
            } else if let Ok(f) = val.parse::<f64>() {
                json!(f)
            } else {
                json!(val)
            }
        }
        // DateIssueCustomField (epoch-millis) and any unknown type: fall back.
        _ => return None,
    };
    Some(json!({"name": name, "$type": cf_type, "value": value}))
}

/// Map an admin `fieldType.id` (`enum[1]`, `user[*]`, `period[1]`, `integer`, …)
/// to the concrete `IssueCustomField` `$type` used in the create body.
fn fieldtype_id_to_cf_type(type_id: &str) -> Option<&'static str> {
    let (base, multi) = match type_id.strip_suffix("[*]") {
        Some(b) => (b, true),
        None => (type_id.strip_suffix("[1]").unwrap_or(type_id), false),
    };
    Some(match (base, multi) {
        ("enum", false) => "SingleEnumIssueCustomField",
        ("enum", true) => "MultiEnumIssueCustomField",
        ("state", _) => "StateIssueCustomField",
        ("user", false) => "SingleUserIssueCustomField",
        ("user", true) => "MultiUserIssueCustomField",
        ("ownedField", false) => "SingleOwnedIssueCustomField",
        ("ownedField", true) => "MultiOwnedIssueCustomField",
        ("version", false) => "SingleVersionIssueCustomField",
        ("version", true) => "MultiVersionIssueCustomField",
        ("build", false) => "SingleBuildIssueCustomField",
        ("build", true) => "MultiBuildIssueCustomField",
        ("group", false) => "SingleGroupIssueCustomField",
        ("group", true) => "MultiGroupIssueCustomField",
        ("text", _) => "TextIssueCustomField",
        ("period", _) => "PeriodIssueCustomField",
        ("integer" | "float" | "string", _) => "SimpleIssueCustomField",
        _ => return None,
    })
}

/// Discover a project's custom fields as `(name, IssueCustomField $type)` pairs.
/// Prefers the admin field config (precise, needs project-admin rights); falls
/// back to sampling `$type` off recent issues, which only needs issue-read access
/// and so works with a plain reporter token.
fn project_field_types(c: &Client, pid: &str, short: &str) -> Vec<(String, String)> {
    if let Ok(cfg) = c.get_all(
        &format!("admin/projects/{}/customFields", seg(pid)),
        &[("fields", "field(name,fieldType(id))")],
    ) {
        let defs: Vec<(String, String)> = cfg
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| {
                let n = f["field"]["name"].as_str()?.to_string();
                let t = f["field"]["fieldType"]["id"].as_str()?;
                Some((n, fieldtype_id_to_cf_type(t)?.to_string()))
            })
            .collect();
        if !defs.is_empty() {
            return defs;
        }
    }
    // Fallback: observe the concrete $type on fields of recent issues.
    let mut seen: std::collections::BTreeMap<String, String> = Default::default();
    if let Ok(issues) = c.get(
        "issues",
        &[
            ("query", &format!("project: {short}")),
            ("fields", "customFields($type,name)"),
            ("$top", "100"),
        ],
    ) {
        for i in issues.as_array().into_iter().flatten() {
            for f in i["customFields"].as_array().into_iter().flatten() {
                if let (Some(n), Some(t)) = (f["name"].as_str(), f["$type"].as_str()) {
                    seen.entry(n.to_string()).or_insert_with(|| t.to_string());
                }
            }
        }
    }
    seen.into_iter().collect()
}

/// Turn `-f` command-syntax specs (e.g. `"State In Progress"`, `"Priority Critical"`)
/// into a native `customFields` array for the create body, resolving each field's
/// type from the project. Returns `None` if the types can't be discovered, a field
/// name doesn't match, or any value can't be represented — signalling the caller to
/// fall back to the two-step `commands` path (never a regression).
fn resolve_custom_fields(c: &Client, pid: &str, short: &str, fields: &[String]) -> Option<Value> {
    let defs = project_field_types(c, pid, short);
    if defs.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(fields.len());
    for spec in fields {
        let spec_l = spec.to_ascii_lowercase();
        // Longest field name that is a whole-word prefix of the spec wins, so
        // "Sprint Board" is preferred over "Sprint" when both exist.
        let (name, cf_type) = defs
            .iter()
            .filter(|(n, _)| {
                let nl = n.to_ascii_lowercase();
                spec_l == nl || spec_l.starts_with(&format!("{nl} "))
            })
            .max_by_key(|(n, _)| n.len())?;
        let value = spec.get(name.len()..).unwrap_or_default();
        out.push(issue_cf_entry(name, cf_type, value)?);
    }
    Some(json!(out))
}

fn api_params(
    fields: Option<&str>,
    query: &[String],
    top: Option<usize>,
    skip: Option<usize>,
) -> Result<Vec<(String, String)>> {
    let mut params = Vec::new();
    if let Some(f) = fields {
        params.push(("fields".to_string(), f.to_string()));
    }
    for q in query {
        let (k, v) = q
            .split_once('=')
            .with_context(|| format!("bad --query {q:?}: expected key=value"))?;
        params.push((k.to_string(), v.to_string()));
    }
    if let Some(t) = top {
        params.push(("$top".to_string(), t.to_string()));
    }
    if let Some(s) = skip {
        params.push(("$skip".to_string(), s.to_string()));
    }
    Ok(params)
}

/// Build a comment `visibility` value from resolved ids. Pure.
fn visibility_payload(public: bool, group_ids: &[String], user_ids: &[String]) -> Value {
    if public {
        return json!({"$type": "UnlimitedVisibility"});
    }
    let refs = |ids: &[String]| ids.iter().map(|i| json!({"id": i})).collect::<Vec<_>>();
    let mut v = json!({"$type": "LimitedVisibility"});
    if !group_ids.is_empty() {
        v["permittedGroups"] = json!(refs(group_ids));
    }
    if !user_ids.is_empty() {
        v["permittedUsers"] = json!(refs(user_ids));
    }
    v
}

fn resolve_group(c: &Client, name: &str) -> Result<String> {
    let groups = c.get_all("groups", &[("fields", "id,name")])?;
    groups
        .as_array()
        .into_iter()
        .flatten()
        .find(|g| {
            g["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        })
        .and_then(|g| g["id"].as_str().map(String::from))
        .with_context(|| format!("group not found: {name}"))
}

fn resolve_user(c: &Client, login: &str) -> Result<String> {
    let users = c.get_all("users", &[("query", login), ("fields", "id,login")])?;
    users
        .as_array()
        .into_iter()
        .flatten()
        .find(|u| {
            u["login"]
                .as_str()
                .is_some_and(|l| l.eq_ignore_ascii_case(login))
        })
        .and_then(|u| u["id"].as_str().map(String::from))
        .with_context(|| format!("user not found: {login}"))
}

fn resolve_visibility(
    c: &Client,
    public: bool,
    groups: &[String],
    users: &[String],
) -> Result<Value> {
    if public {
        return Ok(visibility_payload(true, &[], &[]));
    }
    let gids = groups
        .iter()
        .map(|g| resolve_group(c, g))
        .collect::<Result<Vec<_>>>()?;
    let uids = users
        .iter()
        .map(|u| resolve_user(c, u))
        .collect::<Result<Vec<_>>>()?;
    Ok(visibility_payload(false, &gids, &uids))
}

/// Resolve a tag name to its internal id via GET /api/tags.
fn resolve_tag(c: &Client, name: &str) -> Result<String> {
    let tags = c.get_all("tags", &[("fields", "id,name,owner(login)")])?;
    match pick_tag(&tags, name, None) {
        Err(TagPick::Ambiguous) => {
            let me = c.get("users/me", &[("fields", "login")])?;
            pick_tag(&tags, name, me["login"].as_str()).map_err(|e| e.into_error(&tags, name))
        }
        r => r.map_err(|e| e.into_error(&tags, name)),
    }
}

#[derive(Debug, PartialEq)]
enum TagPick {
    Missing,
    Ambiguous,
}

impl TagPick {
    fn into_error(self, tags: &Value, name: &str) -> anyhow::Error {
        match self {
            Self::Missing => anyhow::anyhow!("tag not found: {name}"),
            Self::Ambiguous => anyhow::anyhow!(
                "tag '{name}' is ambiguous: {}",
                tag_matches(tags, name)
                    .iter()
                    .map(|t| format!(
                        "{} (owner {})",
                        t["name"].as_str().unwrap_or("?"),
                        t["owner"]["login"].as_str().unwrap_or("?")
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

fn tag_matches<'a>(tags: &'a Value, name: &str) -> Vec<&'a Value> {
    tags.as_array()
        .into_iter()
        .flatten()
        .filter(|t| {
            t["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        })
        .collect()
}

/// The id of the tag `name` names (case-insensitive). Among several, an
/// exact-case match wins, then the one owned by `me` when given. Pure.
fn pick_tag(tags: &Value, name: &str, me: Option<&str>) -> Result<String, TagPick> {
    let hits = tag_matches(tags, name);
    let one = |v: Vec<&Value>| match v.as_slice() {
        [t] => Some(t["id"].as_str().unwrap_or_default().to_string()),
        _ => None,
    };
    if hits.is_empty() {
        return Err(TagPick::Missing);
    }
    if let Some(id) = one(hits.clone()) {
        return Ok(id);
    }
    let exact: Vec<&Value> = hits
        .iter()
        .copied()
        .filter(|t| t["name"].as_str() == Some(name))
        .collect();
    if let Some(id) = one(exact.clone()) {
        return Ok(id);
    }
    let pool = if exact.is_empty() { hits } else { exact };
    if let Some(me) = me {
        let mine = pool
            .into_iter()
            .filter(|t| t["owner"]["login"].as_str() == Some(me))
            .collect();
        if let Some(id) = one(mine) {
            return Ok(id);
        }
    }
    Err(TagPick::Ambiguous)
}

/// Extract pull-request state changes (state, optional url) from a
/// PullRequestChangeCategory activity payload, in chronological order. Each
/// activity item's `added` holds PullRequestChange entries whose `state.id` is
/// the PullRequestState (OPEN/MERGED/DECLINED). Pure.
fn pr_changes_from_activities(acts: &Value) -> Vec<(String, Option<String>)> {
    acts.as_array()
        .into_iter()
        .flatten()
        .flat_map(|item| item["added"].as_array().into_iter().flatten())
        .filter_map(|ch| {
            let state = ch["state"]["id"].as_str()?.to_string();
            Some((state, ch["url"].as_str().map(String::from)))
        })
        .collect()
}

/// True when any pull-request change reached MERGED (case-insensitive). OPEN and
/// DECLINED do not count. Pure.
fn has_merged_pr(changes: &[(String, Option<String>)]) -> bool {
    changes
        .iter()
        .any(|(s, _)| s.eq_ignore_ascii_case("merged"))
}

/// Issue object for `show --json`: the fetched issue plus `links`, and
/// `comments` / `pullRequests` when the matching flags were passed. Pure.
fn show_json(
    mut issue: Value,
    links: Vec<Value>,
    comments: Option<Value>,
    prs: Option<&[(String, Option<String>)]>,
) -> Value {
    issue["links"] = Value::Array(links);
    if let Some(cm) = comments {
        issue["comments"] = cm;
    }
    if let Some(prs) = prs {
        issue["pullRequests"] = prs
            .iter()
            .map(|(state, url)| json!({"state": state, "url": url}))
            .collect();
    }
    issue
}

fn user_line(u: &Value) -> String {
    let login = u["login"].as_str().unwrap_or("?");
    [u["name"].as_str(), u["email"].as_str()]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .fold(login.to_string(), |acc, s| format!("{acc}  {s}"))
}

/// `server ls --json` records: name, url, default flag. Tokens never leave the
/// config. Pure.
fn servers_json(cfg: &Config) -> Value {
    cfg.servers
        .iter()
        .map(|(name, (url, _))| {
            json!({"name": name, "url": url, "default": cfg.default.as_deref() == Some(name)})
        })
        .collect()
}

/// Fetch an issue's pull-request state changes from the activity stream, as
/// (state, optional url) tuples. One small request scoped to the PR category.
fn fetch_pr_changes(c: &Client, id: &str) -> Result<Vec<(String, Option<String>)>> {
    let acts = c.get_all(
        &format!("issues/{}/activities", seg(id)),
        &[
            ("categories", "PullRequestChangeCategory"),
            ("fields", PR_ACTIVITY_FIELDS),
        ],
    )?;
    Ok(pr_changes_from_activities(&acts))
}

fn issue_ref(id: &str) -> Value {
    // internal ids look like "2-123"; anything else is treated as readable (DEMO-1)
    let internal = id.split_once('-').is_some_and(|(a, b)| {
        !a.is_empty() && !b.is_empty() && a.chars().chain(b.chars()).all(|c| c.is_ascii_digit())
    });
    if internal {
        json!({"id": id})
    } else {
        json!({"idReadable": id})
    }
}

fn visibility_marker(vis: &Value) -> String {
    if vis["$type"].as_str() != Some("LimitedVisibility") {
        return String::new();
    }
    let names = |key: &str, field: &str| {
        vis[key]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v[field].as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default()
    };
    let users = names("permittedUsers", "login");
    let groups = names("permittedGroups", "name");
    let mut parts = vec![];
    if !users.is_empty() {
        parts.push(format!("users={users}"));
    }
    if !groups.is_empty() {
        parts.push(format!("groups={groups}"));
    }
    format!(" [locked: {}]", parts.join("; "))
}

fn print_comments(c: &Client, id: &str) -> Result<()> {
    let comments = c.get_all(
        &format!("issues/{}/comments", seg(id)),
        &[("fields", COMMENT_FIELDS)],
    )?;
    let list: Vec<Value> = display_safe(comments)
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|cm| cm["deleted"].as_bool() != Some(true))
        .collect();
    if list.is_empty() {
        println!("no comments");
    }
    let t = Theme::detect();
    let (ks, ws) = (t.key, t.assignee);
    for cm in &list {
        anstream::println!(
            "{ks}[{} {ks:#}{ws}{}{ws:#}{ks}] ({}){}{ks:#} {}",
            local_date(&cm["created"]),
            cm["author"]["login"].as_str().unwrap_or("?"),
            cm["id"].as_str().unwrap_or("?"),
            visibility_marker(&cm["visibility"]),
            render_text(cm["text"].as_str().unwrap_or("").trim_end())
        );
    }
    Ok(())
}

/// The relation phrase to display for a link group, picked by its direction:
/// outward (and the undirected "both") reads source→target, inward reads back.
fn link_phrase(group: &Value) -> &str {
    let lt = &group["linkType"];
    match group["direction"].as_str() {
        Some("INWARD") => lt["targetToSource"].as_str().unwrap_or(""),
        _ => lt["sourceToTarget"].as_str().unwrap_or(""),
    }
}

/// Fetch an issue's links, keeping only groups that actually contain issues.
fn fetch_links(c: &Client, id: &str, fields: &str) -> Result<Vec<Value>> {
    let links = c.get_all(&format!("issues/{}/links", seg(id)), &[("fields", fields)])?;
    Ok(links
        .as_array()
        .into_iter()
        .flatten()
        .filter(|g| g["issues"].as_array().is_some_and(|a| !a.is_empty()))
        .cloned()
        .collect())
}

/// Print link groups, one linked issue per line: `phrase  ID  summary`.
fn print_link_groups(groups: &[Value], t: &Theme) {
    let (ids, ks) = (t.id, t.key);
    for g in groups {
        let phrase = link_phrase(g);
        for li in g["issues"].as_array().into_iter().flatten() {
            anstream::println!(
                "{ks}{phrase}{ks:#}  {ids}{}{ids:#}  {}",
                li["idReadable"].as_str().unwrap_or("?"),
                li["summary"].as_str().unwrap_or("")
            );
        }
    }
}

/// Print an issue's links, one linked issue per line: `phrase  ID  summary`.
fn print_links(c: &Client, id: &str) -> Result<()> {
    let groups: Vec<Value> = fetch_links(c, id, LINK_FIELDS)?
        .into_iter()
        .map(display_safe)
        .collect();
    if groups.is_empty() {
        println!("no links");
        return Ok(());
    }
    print_link_groups(&groups, &Theme::detect());
    Ok(())
}

/// Find the link-group id whose relation phrase matches `phrase`
/// (case-insensitive). Lists the server's accepted phrases on a miss.
fn resolve_link_group(c: &Client, id: &str, phrase: &str) -> Result<String> {
    let links = c.get_all(
        &format!("issues/{}/links", seg(id)),
        &[("fields", LINK_FIELDS)],
    )?;
    let groups: Vec<Value> = links.as_array().cloned().unwrap_or_default();
    if let Some(g) = groups
        .iter()
        .find(|g| link_phrase(g).eq_ignore_ascii_case(phrase))
    {
        return Ok(g["id"].as_str().unwrap_or_default().to_string());
    }
    let mut phrases: Vec<&str> = groups
        .iter()
        .map(link_phrase)
        .filter(|p| !p.is_empty())
        .collect();
    phrases.sort_unstable();
    phrases.dedup();
    bail!(
        "unknown link phrase {phrase:?}; this server accepts: {}",
        phrases.join(", ")
    )
}

/// Resolve an issue's readable id to its internal database id (needed to
/// address a link's target on delete).
fn internal_id(c: &Client, id: &str) -> Result<String> {
    let i = c.get(&format!("issues/{}", seg(id)), &[("fields", "id")])?;
    i["id"]
        .as_str()
        .map(String::from)
        .with_context(|| format!("no such issue: {id}"))
}

const QUERY_HELP: &str = "YouTrack query syntax:
  project: DEMO              #Unresolved | #Resolved | #me (assigned to me)
  State: Open               State: -Done (negate)   State: {In Progress} (multiword -> braces)
  Priority: Critical        assignee: me|login      reporter: login    type: Bug
  created: today            updated: {This week}    created: 2026-06-01 .. 2026-06-11
  summary: word             bare words = full-text search
  sort by: updated desc     sort by: priority asc
Terms combine with AND by default; use 'or' explicitly.
Examples:
  yt read issue ls \"project: DEMO #Unresolved sort by: updated desc\"
  yt read issue ls \"project: DEMO State: -Done assignee: me\"
  yt write issue cmd \"State {In Progress} assignee me\" DEMO-12";

// --- self-update / update notice -----------------------------------------

const REPO: &str = "DorskFR/yt";
const UPDATE_CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;

/// Parse a `MAJOR.MINOR.PATCH` (optionally `v`-prefixed) version into a tuple
/// for ordering. Trailing pre-release/build metadata is ignored. Pure.
fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let v = v.trim().trim_start_matches('v');
    // drop any -prerelease/+build suffix
    let core = v.split(['-', '+']).next().unwrap_or(v);
    let mut it = core.split('.');
    let maj = it.next()?.parse().ok()?;
    let min = it.next().unwrap_or("0").parse().ok()?;
    let pat = it.next().unwrap_or("0").parse().ok()?;
    Some((maj, min, pat))
}

/// Is `latest` strictly newer than `current`? Unparseable versions => false. Pure.
fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// GitHub release-asset name for the host platform, e.g. `yt-linux-amd64`.
/// None on unsupported os/arch. Pure (reads compile-time consts).
fn asset_name() -> Option<&'static str> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "yt-linux-amd64",
        ("linux", "aarch64") => "yt-linux-arm64",
        ("macos", "aarch64") => "yt-darwin-arm64",
        ("macos", "x86_64") => "yt-darwin-amd64",
        _ => return None,
    })
}

fn update_cache_path() -> std::path::PathBuf {
    config_path().with_file_name("update-check.json")
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn newest_semver_tag(releases: &Value) -> Option<(String, String)> {
    releases
        .as_array()?
        .iter()
        .filter_map(|r| {
            let tag = r["tag_name"].as_str()?;
            parse_version(tag).map(|v| (v, tag))
        })
        .max_by_key(|(v, _)| *v)
        .map(|(_, tag)| (tag.to_string(), tag.trim_start_matches('v').to_string()))
}

/// Query GitHub for the latest release; returns (tag, version-without-v).
/// Cannot use /releases/latest: the rolling `latest` release shadows it.
/// Time-boxed; any failure is an error the caller can swallow.
fn fetch_latest_release() -> Result<(String, String)> {
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=20");
    let res = http_agent(None, None)
        .get(&url)
        .header("User-Agent", format!("yt/{}", env!("CARGO_PKG_VERSION")))
        .header("Accept", "application/vnd.github+json")
        .config()
        .timeout_global(Some(std::time::Duration::from_secs(4)))
        .build()
        .call();
    let v = read(res)?;
    newest_semver_tag(&v).context("no semver release found")
}

/// Best-effort: print a one-line notice to stderr when a newer release exists.
/// Uses a cached check (refreshed at most once per interval) so most runs do no
/// network IO. Silent on any failure, when opted out, or when not a TTY.
fn maybe_print_update_notice() {
    if agent_enabled() || std::env::var_os("YT_NO_UPDATE_CHECK").is_some() {
        return;
    }
    // Only nag interactive users; never pollute piped/agent output.
    if !std::io::stderr().is_terminal() {
        return;
    }
    let current = env!("CARGO_PKG_VERSION");
    let path = update_cache_path();
    let cached: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    let checked_at = cached["checked_at"].as_u64().unwrap_or(0);
    let mut latest = cached["latest"].as_str().unwrap_or("").to_string();

    if now_secs().saturating_sub(checked_at) >= UPDATE_CHECK_INTERVAL_SECS {
        // stale (or absent): refresh in the foreground but time-boxed.
        // A failed check is cached too, so offline runs don't retry every time.
        if let Ok((_, v)) = fetch_latest_release() {
            latest = v;
        }
        let _ = std::fs::create_dir_all(path.parent().unwrap_or(&path));
        let _ = std::fs::write(
            &path,
            serde_json::to_string(&json!({"checked_at": now_secs(), "latest": latest}))
                .unwrap_or_default(),
        );
    }

    if !latest.is_empty() && is_newer(&latest, current) {
        eprintln!("update available: {current} -> {latest} (run: yt write update)");
    }
}

/// The hash for exactly `asset` in `sha256sum` output (text or `*binary` mode). Pure.
fn checksum_for(sums: &str, asset: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (hash, name) = l.split_once(char::is_whitespace)?;
        (name.trim().trim_start_matches('*') == asset).then(|| hash.to_string())
    })
}

/// Download the latest release binary for this platform, verify its sha256
/// against the release `SHA256SUMS`, and atomically replace the running exe.
fn self_update(force: bool) -> Result<()> {
    let current = env!("CARGO_PKG_VERSION");
    let asset = asset_name().with_context(|| {
        format!(
            "unsupported platform: {}/{} (no prebuilt binary)",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;
    let (tag, latest) = fetch_latest_release()?;
    if !force && !is_newer(&latest, current) {
        println!("already up to date ({current})");
        return Ok(());
    }

    let base = format!("https://github.com/{REPO}/releases/download/{tag}");
    let ua = format!("yt/{current}");

    // Fetch the checksums file and find the line for our asset.
    let agent = http_agent(None, None);
    let sums = agent
        .get(format!("{base}/SHA256SUMS"))
        .header("User-Agent", &ua)
        .config()
        .timeout_global(Some(std::time::Duration::from_secs(30)))
        .build()
        .call();
    let sums = check(sums)
        .and_then(|mut r| Ok(r.body_mut().read_to_string()?))
        .context("fetching SHA256SUMS")?;
    let want = checksum_for(&sums, asset)
        .with_context(|| format!("no checksum for {asset} in SHA256SUMS"))?;

    // Download the binary into memory and verify before touching disk.
    eprintln!("downloading {asset} {latest}...");
    let bytes = {
        let res = agent
            .get(format!("{base}/{asset}"))
            .header("User-Agent", &ua)
            .config()
            .timeout_global(Some(std::time::Duration::from_secs(120)))
            .build()
            .call();
        let mut buf = Vec::new();
        check(res)
            .and_then(|r| Ok(r.into_body().into_reader().read_to_end(&mut buf)?))
            .with_context(|| format!("downloading {asset}"))?;
        buf
    };

    use sha2::{Digest, Sha256};
    let got = format!("{:x}", Sha256::digest(&bytes));
    if !got.eq_ignore_ascii_case(&want) {
        bail!("checksum mismatch for {asset}: expected {want}, got {got} (aborting, binary untouched)");
    }

    // Atomic-ish replace: write next to the current exe, then rename over it.
    // rename(2) swaps the inode, so a running process keeps its old text pages.
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .context("cannot locate current executable")?;
    let dir = exe.parent().context("executable has no parent dir")?;
    let tmp = dir.join(format!(".yt-update-{}", std::process::id()));
    std::fs::File::create(&tmp)
        .and_then(|mut f| {
            std::io::Write::write_all(&mut f, &bytes)?;
            f.sync_all()
        })
        .with_context(|| {
            format!(
            "cannot write to {} — is the install dir writable? (try with appropriate permissions)",
            dir.display()
        )
        })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    if let Err(e) = std::fs::rename(&tmp, &exe) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("replacing {}", exe.display()));
    }
    println!("updated {current} -> {latest}");
    Ok(())
}

/// Commands that operate purely on local state (completion scripts, the query
/// cheat sheet, self-update, and the credential store) and so never build an API
/// client. Handled before `Client::resolve`. Returns true when it handled `cmd`.
fn run_local(cmd: &Cmd) -> Result<bool> {
    match cmd {
        Cmd::Completions { shell } => {
            let mut command = Cli::command();
            let name = command.get_name().to_string();
            clap_complete::generate(*shell, &mut command, name, &mut anstream::stdout());
        }
        Cmd::Read {
            json,
            cmd: ReadCmd::QueryHelp,
        } => {
            if *json {
                print_json(&json!({"text": QUERY_HELP}))?;
            } else {
                println!("{QUERY_HELP}");
            }
        }
        Cmd::Write {
            cmd: WriteCmd::Update { force },
        } => self_update(*force)?,
        Cmd::Read {
            json,
            cmd: ReadCmd::Server {
                cmd: ReadServerCmd::Ls,
            },
        } => {
            let cfg = Config::load()?;
            if *json {
                print_json(&servers_json(&cfg))?;
                return Ok(true);
            }
            if cfg.servers.is_empty() {
                println!("no servers configured; run `yt write server auth URL TOKEN [name]`");
            }
            for (name, (url, _)) in &cfg.servers {
                let mark = if cfg.default.as_deref() == Some(name) {
                    "*"
                } else {
                    " "
                };
                println!("{mark} {name}  {url}");
            }
        }
        Cmd::Write {
            cmd:
                WriteCmd::Server {
                    cmd: WriteServerCmd::Auth { url, token, name },
                },
        } => {
            if token.as_deref().is_some_and(|t| t != "-") {
                eprintln!(
                    "warning: a token on the command line ends up in shell history and the process list; omit it or pass \"-\" to read it from stdin"
                );
            }
            let token = read_token(token.as_deref())?;
            let mut cfg = Config::load()?;
            let name = name.clone().unwrap_or_else(|| "default".to_string());
            if name == "default" && cfg.servers.contains_key("default") {
                eprintln!(
                    "warning: overwriting existing 'default' server (pass a name to keep both)"
                );
            }
            cfg.servers.insert(name.clone(), (url.clone(), token));
            // first server added becomes the default
            if cfg.default.is_none() {
                cfg.default = Some(name.clone());
            }
            cfg.save()?;
            println!("saved server '{name}' to {}", config_path().display());
        }
        Cmd::Write {
            cmd:
                WriteCmd::Server {
                    cmd: WriteServerCmd::Default { name },
                },
        } => {
            let mut cfg = Config::load()?;
            if !cfg.servers.contains_key(name) {
                bail!("no server named '{name}': run `yt read server ls` to list");
            }
            cfg.default = Some(name.clone());
            cfg.save()?;
            println!("default server is now '{name}'");
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    set_agent_mode(agent_mode(
        cli.agent,
        std::env::var("YT_AGENT").ok().as_deref(),
    ));
    if run_local(&cli.cmd)? {
        return Ok(());
    }
    let silent = mute_notifications(
        cli.silent,
        std::env::var("YT_MUTE_NOTIFICATIONS").ok().as_deref(),
    );
    let c = Client::resolve(cli.server.as_deref(), silent)?;

    // The remaining commands all hit the API. Local-only variants (completions,
    // query-help, server config) were handled by `run_local` above.
    match cli.cmd {
        Cmd::Read {
            json,
            cmd:
                ReadCmd::Issue {
                    cmd:
                        ReadIssueCmd::Ls {
                            query,
                            limit,
                            skip,
                            full,
                            merged_pr,
                        },
                },
        } => {
            let base = if json { LIST_FIELDS_JSON } else { LIST_FIELDS };
            let fields = if full {
                format!("{base},description")
            } else {
                base.into()
            };
            let issues = c.get(
                "issues",
                &[
                    ("query", &query),
                    ("fields", &fields),
                    ("$top", &limit.to_string()),
                    ("$skip", &skip.to_string()),
                ],
            )?;
            let fetched = issues.as_array().cloned().unwrap_or_default();
            // --merged-pr post-filters the page with one vcsChanges call per row.
            // It filters *after* $top, so -n caps API calls, not surviving rows.
            let list: Vec<Value> = if merged_pr {
                let mut kept = Vec::new();
                for i in &fetched {
                    let id = i["idReadable"].as_str().unwrap_or_default();
                    if has_merged_pr(&fetch_pr_changes(&c, id)?) {
                        kept.push(i.clone());
                    }
                }
                kept
            } else {
                fetched.clone()
            };
            if json {
                print_json(&Value::Array(list))?;
                if fetched.len() == limit {
                    eprintln!("{}", limit_hint(limit, skip));
                }
                return Ok(());
            }
            if list.is_empty() {
                if merged_pr && !fetched.is_empty() {
                    println!("no matches in this page ({} fetched)", fetched.len());
                } else {
                    println!("no matches");
                }
                if fetched.len() == limit {
                    eprintln!("{}", limit_hint(limit, skip));
                }
                return Ok(());
            }
            let list: Vec<Value> = list.into_iter().map(display_safe).collect();
            let theme = Theme::detect();
            let cells: Vec<[String; 4]> = list.iter().map(ls_cells).collect();
            let widths = ls_widths(&cells);
            for (i, c) in list.iter().zip(&cells) {
                anstream::println!("{}", ls_line(i, c, &widths, &theme));
                if full {
                    if let Some(d) = i["description"].as_str().filter(|d| !d.is_empty()) {
                        for line in render_text(d.trim_end()).lines() {
                            anstream::println!("  {line}");
                        }
                        println!();
                    }
                }
            }
            if fetched.len() == limit {
                eprintln!("{}", limit_hint(limit, skip));
            }
        }
        Cmd::Read {
            json,
            cmd:
                ReadCmd::Issue {
                    cmd: ReadIssueCmd::Show { id, comments, pr },
                },
        } => {
            let fields = if json {
                ISSUE_FIELDS_JSON
            } else {
                ISSUE_FIELDS
            };
            let i = c.get(&format!("issues/{}", seg(&id)), &[("fields", fields)])?;
            if json {
                let rid = i["idReadable"].as_str().unwrap_or(&id).to_string();
                let links = fetch_links(&c, &rid, LINK_FIELDS_JSON)?;
                let cm = if comments {
                    Some(c.get_all(
                        &format!("issues/{}/comments", seg(&rid)),
                        &[("fields", COMMENT_FIELDS_JSON)],
                    )?)
                } else {
                    None
                };
                let prs = if pr {
                    Some(fetch_pr_changes(&c, &rid)?)
                } else {
                    None
                };
                print_json(&show_json(i, links, cm, prs.as_deref()))?;
                return Ok(());
            }
            let i = display_safe(i);
            let t = Theme::detect();
            let (ids, hd) = (t.id, t.heading);
            anstream::println!(
                "{ids}{}{ids:#}  {}",
                i["idReadable"].as_str().unwrap_or(&id),
                i["summary"].as_str().unwrap_or("")
            );
            anstream::println!("{}", meta_line(&meta_pairs(&i), &t));
            let link = t.url;
            anstream::println!(
                "{link}{}{link:#}",
                c.web_url(i["idReadable"].as_str().unwrap_or(&id))
            );
            if let Some(d) = i["description"].as_str().filter(|d| !d.is_empty()) {
                anstream::println!("\n{}", render_text(d.trim_end()));
            }
            let links = fetch_links(&c, i["idReadable"].as_str().unwrap_or(&id), LINK_FIELDS)?;
            let links: Vec<Value> = links.into_iter().map(display_safe).collect();
            if !links.is_empty() {
                anstream::println!("\n{hd}-- links --{hd:#}");
                print_link_groups(&links, &t);
            }
            if pr {
                let prs = fetch_pr_changes(&c, i["idReadable"].as_str().unwrap_or(&id))?;
                anstream::println!("\n{hd}-- pull requests --{hd:#}");
                if prs.is_empty() {
                    println!("no pull requests");
                }
                for (state, url) in &prs {
                    let state = sanitize_display(state);
                    let (ss, us) = (t.state(&state), t.url);
                    anstream::println!(
                        "{ss}{state}{ss:#}  {us}{}{us:#}",
                        sanitize_display(url.as_deref().unwrap_or(""))
                    );
                }
            }
            if comments {
                anstream::println!("\n{hd}-- comments --{hd:#}");
                print_comments(&c, i["idReadable"].as_str().unwrap_or(&id))?;
            }
        }
        Cmd::Write {
            cmd:
                WriteCmd::Issue {
                    cmd:
                        WriteIssueCmd::New {
                            project,
                            summary,
                            desc,
                            field,
                        },
                },
        } => {
            let (pid, short) = resolve_project(&c, &project)?;
            let summary = text_arg(summary)?;
            let desc = desc.map(text_arg).transpose()?;
            let mut body = json!({"project": {"id": pid}, "summary": summary});
            if let Some(d) = desc {
                body["description"] = json!(d);
            }
            // Prefer setting custom fields atomically in the create call, so no
            // separate mutation fires project workflows (e.g. auto-assign on state
            // change) and there's no created-but-unconfigured partial-failure window.
            // If any field can't be resolved to a native type, fall back below.
            let mut embedded = if field.is_empty() {
                false
            } else if let Some(cf) = resolve_custom_fields(&c, &pid, &short, &field) {
                body["customFields"] = cf;
                true
            } else {
                false
            };
            let created = match c.post("issues", &[("fields", "idReadable")], body.clone()) {
                Err(e) if embedded && e.to_string().starts_with("HTTP 400") => {
                    embedded = false;
                    if let Some(o) = body.as_object_mut() {
                        o.remove("customFields");
                    }
                    c.post("issues", &[("fields", "idReadable")], body)?
                }
                r => r?,
            };
            let id = created["idReadable"]
                .as_str()
                .context("create returned no id")?
                .to_string();
            if !field.is_empty() && !embedded {
                // Fallback: forgiving command-syntax endpoint (a second request).
                c.post(
                    "commands",
                    &[],
                    json!({"query": field.join(" "), "issues": [{"idReadable": id}]}),
                )
                .with_context(|| format!("{id} created, but setting fields failed"))?;
            }
            println!("{id}");
        }
        Cmd::Write {
            cmd:
                WriteCmd::Issue {
                    cmd: WriteIssueCmd::Edit { id, summary, desc },
                },
        } => {
            let summary = summary.map(text_arg).transpose()?;
            let desc = desc.map(text_arg).transpose()?;
            if summary.is_none() && desc.is_none() {
                bail!("nothing to edit: pass --summary and/or --desc");
            }
            let mut body = json!({});
            if let Some(s) = summary {
                body["summary"] = json!(s);
            }
            if let Some(d) = desc {
                body["description"] = json!(d);
            }
            c.post(
                &format!("issues/{}", seg(&id)),
                &[("fields", "idReadable")],
                body,
            )?;
            println!("{id}");
        }
        Cmd::Write {
            cmd:
                WriteCmd::Issue {
                    cmd:
                        WriteIssueCmd::Comment {
                            id,
                            text,
                            public,
                            group,
                            user,
                        },
                },
        } => {
            let text = text_arg(text.unwrap_or_else(|| "-".into()))?;
            if text.is_empty() {
                bail!("empty comment");
            }
            let mut body = json!({"text": text});
            if public || !group.is_empty() || !user.is_empty() {
                body["visibility"] = resolve_visibility(&c, public, &group, &user)?;
            }
            let created = c.post(
                &format!("issues/{}/comments", seg(&id)),
                &[("fields", "id")],
                body,
            )?;
            println!("{}", created["id"].as_str().unwrap_or("ok"));
        }
        Cmd::Write {
            cmd:
                WriteCmd::Issue {
                    cmd:
                        WriteIssueCmd::CommentEdit {
                            issue,
                            comment_id,
                            text,
                        },
                },
        } => {
            let text = text_arg(text.unwrap_or_else(|| "-".into()))?;
            if text.is_empty() {
                bail!("empty comment");
            }
            c.post(
                &format!("issues/{}/comments/{}", seg(&issue), seg(&comment_id)),
                &[("fields", "id")],
                json!({ "text": text }),
            )?;
            println!("{comment_id} updated");
        }
        Cmd::Write {
            cmd:
                WriteCmd::Issue {
                    cmd:
                        WriteIssueCmd::CommentDelete {
                            issue,
                            comment_id,
                            permanent,
                        },
                },
        } => {
            let path = format!("issues/{}/comments/{}", seg(&issue), seg(&comment_id));
            c.post(&path, &[("fields", "id")], json!({ "deleted": true }))?;
            if permanent {
                c.delete(&path).context(
                    "comment was trashed but not erased: the token lacks permission to delete comments permanently",
                )?;
                println!("{comment_id} erased");
            } else {
                println!("{comment_id} deleted");
            }
        }
        Cmd::Write {
            cmd:
                WriteCmd::Issue {
                    cmd:
                        WriteIssueCmd::CommentVisibility {
                            issue,
                            comment_id,
                            public,
                            group,
                            user,
                        },
                },
        } => {
            let vis = resolve_visibility(&c, public, &group, &user)?;
            c.post(
                &format!("issues/{}/comments/{}", seg(&issue), seg(&comment_id)),
                &[("fields", "id")],
                json!({"visibility": vis}),
            )?;
            let cm = c.get(
                &format!("issues/{}/comments/{}", seg(&issue), seg(&comment_id)),
                &[("fields", COMMENT_FIELDS)],
            )?;
            let marker = visibility_marker(&display_safe(cm)["visibility"]);
            if marker.is_empty() {
                println!("{comment_id} public");
            } else {
                println!("{comment_id}{marker}");
            }
        }
        Cmd::Read {
            json,
            cmd: ReadCmd::Issue {
                cmd: ReadIssueCmd::Comments { id },
            },
        } => {
            if json {
                let comments = c.get_all(
                    &format!("issues/{}/comments", seg(&id)),
                    &[("fields", COMMENT_FIELDS_JSON)],
                )?;
                print_json(&comments)?;
            } else {
                print_comments(&c, &id)?;
            }
        }
        Cmd::Read {
            json,
            cmd: ReadCmd::Issue {
                cmd: ReadIssueCmd::Links { id },
            },
        } => {
            if json {
                let links = c.get_all(
                    &format!("issues/{}/links", seg(&id)),
                    &[("fields", LINK_FIELDS_JSON)],
                )?;
                print_json(&links)?;
            } else {
                print_links(&c, &id)?;
            }
        }
        Cmd::Write {
            cmd:
                WriteCmd::Issue {
                    cmd: WriteIssueCmd::Link { id, phrase, target },
                },
        } => {
            let group = resolve_link_group(&c, &id, &phrase)?;
            c.post(
                &format!("issues/{}/links/{}/issues", seg(&id), seg(&group)),
                &[("fields", "idReadable")],
                json!({"idReadable": target}),
            )?;
            println!("{id} {phrase} {target}");
        }
        Cmd::Write {
            cmd:
                WriteCmd::Issue {
                    cmd: WriteIssueCmd::Unlink { id, phrase, target },
                },
        } => {
            let group = resolve_link_group(&c, &id, &phrase)?;
            let tid = internal_id(&c, &target)?;
            c.delete(&format!(
                "issues/{}/links/{}/issues/{}",
                seg(&id),
                seg(&group),
                seg(&tid)
            ))?;
            println!("{id} unlinked {target}");
        }
        Cmd::Read {
            json,
            cmd:
                ReadCmd::Issue {
                    cmd: ReadIssueCmd::Attachments { id, out },
                },
        } => {
            let fields = if json {
                "id,name,size,mimeType,created,author(id,login),url"
            } else {
                "id,name,size,url"
            };
            let atts = c.get_all(
                &format!("issues/{}/attachments", seg(&id)),
                &[("fields", fields)],
            )?;
            if json {
                print_json(&atts)?;
                return Ok(());
            }
            let list = atts.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("no attachments");
                return Ok(());
            }
            match out {
                None => {
                    for a in &display_safe(Value::Array(list))
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                    {
                        println!(
                            "{}  {}",
                            a["name"].as_str().unwrap_or("?"),
                            a["size"].as_i64().unwrap_or(0)
                        );
                    }
                }
                Some(dir) => {
                    let dir = dir.as_deref().unwrap_or(".");
                    std::fs::create_dir_all(dir)?;
                    let mut used = std::collections::HashSet::new();
                    for a in &list {
                        let id: String = a["id"]
                            .as_str()
                            .unwrap_or_default()
                            .chars()
                            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                            .collect();
                        let id = if id.is_empty() {
                            "unknown"
                        } else {
                            id.as_str()
                        };
                        let name = unique_file_name(
                            safe_file_name(a["name"].as_str().unwrap_or(""), id),
                            id,
                            &mut used,
                        );
                        let url = a["url"]
                            .as_str()
                            .with_context(|| format!("attachment '{name}' has no url"))?;
                        let bytes = c.get_bytes(url)?;
                        let Some((mut file, path)) =
                            create_new_file(std::path::Path::new(dir), &name, id)?
                        else {
                            eprintln!(
                                "skipped {}: {} and {} already exist",
                                sanitize_display(a["name"].as_str().unwrap_or("?")),
                                name,
                                id_suffixed(&name, id)
                            );
                            continue;
                        };
                        std::io::Write::write_all(&mut file, &bytes)
                            .with_context(|| format!("cannot write {}", path.display()))?;
                        println!(
                            "{}  {}",
                            sanitize_display(&path.display().to_string()),
                            bytes.len()
                        );
                    }
                }
            }
        }
        Cmd::Write {
            cmd:
                WriteCmd::Issue {
                    cmd: WriteIssueCmd::Attach { id, files, comment },
                },
        } => {
            let path = match &comment {
                Some(cid) => format!("issues/{}/comments/{}/attachments", seg(&id), seg(cid)),
                None => format!("issues/{}/attachments", seg(&id)),
            };
            for f in &files {
                let a = display_safe(c.post_file(&path, &[("fields", "id,name")], f)?);
                println!(
                    "{}  {}",
                    a["id"].as_str().unwrap_or("?"),
                    a["name"].as_str().unwrap_or("?")
                );
            }
        }
        Cmd::Write {
            cmd:
                WriteCmd::Issue {
                    cmd:
                        WriteIssueCmd::Cmd {
                            command,
                            ids,
                            comment,
                        },
                },
        } => {
            let comment = comment.map(text_arg).transpose()?;
            let mut body = json!({"query": command, "issues": ids.iter().map(|i| issue_ref(i)).collect::<Vec<_>>()});
            if let Some(m) = comment {
                body["comment"] = json!(m);
            }
            c.post("commands", &[], body)?;
            println!("ok");
        }
        Cmd::Read {
            json,
            cmd: ReadCmd::Issue {
                cmd: ReadIssueCmd::Tags,
            },
        } => {
            let tags = c.get_all("tags", &[("fields", "id,name")])?;
            if json {
                print_json(&tags)?;
                return Ok(());
            }
            let list = display_safe(tags).as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("no tags");
            }
            for t in &list {
                println!("{}", t["name"].as_str().unwrap_or("?"));
            }
        }
        Cmd::Write {
            cmd:
                WriteCmd::Issue {
                    cmd: WriteIssueCmd::Tag { id, tag },
                },
        } => {
            let tid = resolve_tag(&c, &tag)?;
            c.post(
                &format!("issues/{}/tags", seg(&id)),
                &[],
                json!({"id": tid}),
            )?;
            println!("ok");
        }
        Cmd::Write {
            cmd:
                WriteCmd::Issue {
                    cmd: WriteIssueCmd::Untag { id, tag },
                },
        } => {
            let tid = resolve_tag(&c, &tag)?;
            c.delete(&format!("issues/{}/tags/{}", seg(&id), seg(&tid)))?;
            println!("ok");
        }
        Cmd::Read {
            json,
            cmd: ReadCmd::Project {
                cmd: ReadProjectCmd::Ls { all },
            },
        } => {
            let fields = if json {
                "id,shortName,name,archived"
            } else {
                "shortName,name,archived"
            };
            let projects = c.get_all("admin/projects", &[("fields", fields)])?;
            let list = visible_projects(&projects, all);
            if json {
                print_json(&Value::Array(list))?;
                return Ok(());
            }
            for p in list.into_iter().map(display_safe) {
                println!("{}", project_line(&p));
            }
        }
        Cmd::Write {
            cmd:
                WriteCmd::Project {
                    cmd:
                        WriteProjectCmd::Edit {
                            project,
                            name,
                            description,
                            leader,
                            archived,
                        },
                },
        } => {
            let (pid, _) = resolve_project(&c, &project)?;
            let description = description.map(text_arg).transpose()?;
            let leader_id = leader.as_deref().map(|l| resolve_user(&c, l)).transpose()?;
            let body = project_edit_body(
                name.as_deref(),
                description.as_deref(),
                leader_id.as_deref(),
                archived,
            )
            .context("nothing to change")?;
            let updated = c.post(
                &format!("admin/projects/{}", seg(&pid)),
                &[("fields", "shortName,name")],
                body,
            )?;
            println!("{}", project_line(&display_safe(updated)));
        }
        Cmd::Write {
            cmd:
                WriteCmd::Project {
                    cmd: WriteProjectCmd::Create { short, name },
                },
        } => {
            // leader is required; resolve the current user's id to populate it
            let me = c.get("users/me", &[("fields", "id")])?;
            let leader = me["id"]
                .as_str()
                .context("could not resolve current user")?;
            let created = c.post(
                "admin/projects",
                &[("fields", "id,shortName")],
                json!({"name": name, "shortName": short, "leader": {"id": leader}}),
            )?;
            let created = display_safe(created);
            println!(
                "{}  {}",
                created["shortName"].as_str().unwrap_or(&short),
                created["id"].as_str().unwrap_or("?")
            );
        }
        Cmd::Read {
            json,
            cmd:
                ReadCmd::Project {
                    cmd: ReadProjectCmd::Fields { project },
                },
        } => {
            let (pid, short) = resolve_project(&c, &project)?;
            let field_spec = if json {
                "id,canBeEmpty,field(id,name,fieldType(id,valueType)),bundle(id,values(id,name,archived))"
            } else {
                "canBeEmpty,field(name,fieldType(valueType)),bundle(values(name,archived))"
            };
            let fields = c.get_all(
                &format!("admin/projects/{}/customFields", seg(&pid)),
                &[("fields", field_spec)],
            )?;
            if json {
                print_json(&fields)?;
                return Ok(());
            }
            let field_list = display_safe(fields).as_array().cloned().unwrap_or_default();
            let short = sanitize_display(&short).into_owned();
            if field_list.is_empty() {
                // field config needs project-admin rights; fall back to values observed on recent issues
                let issues = c.get(
                    "issues",
                    &[
                        ("query", &format!("project: {short}")),
                        ("fields", "customFields(name,value(name,login,text))"),
                        ("$top", "100"),
                    ],
                )?;
                let mut seen: std::collections::BTreeMap<
                    String,
                    std::collections::BTreeSet<String>,
                > = Default::default();
                for i in display_safe(issues).as_array().into_iter().flatten() {
                    for f in i["customFields"].as_array().into_iter().flatten() {
                        if let (Some(n), Some(v)) = (f["name"].as_str(), cf_value(&f["value"])) {
                            seen.entry(n.into()).or_default().insert(v);
                        }
                    }
                }
                if seen.is_empty() {
                    bail!("no field info available for {short} (no admin access, no issues to sample)");
                }
                println!("# {short}: values observed on recent issues (field config not readable with this token)");
                for (name, values) in &seen {
                    println!(
                        "{name}: {}",
                        values.iter().cloned().collect::<Vec<_>>().join(", ")
                    );
                }
                return Ok(());
            }
            println!("# {short}: * = required");
            for f in &field_list {
                let name = f["field"]["name"].as_str().unwrap_or("?");
                let req = if f["canBeEmpty"].as_bool() == Some(false) {
                    "*"
                } else {
                    ""
                };
                let ty = f["field"]["fieldType"]["valueType"].as_str().unwrap_or("?");
                let values: Vec<_> = f["bundle"]["values"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|v| v["archived"].as_bool() != Some(true))
                    .filter_map(|v| v["name"].as_str())
                    .collect();
                if values.is_empty() {
                    println!("{name}{req} ({ty})");
                } else {
                    println!("{name}{req} ({ty}): {}", values.join(", "));
                }
            }
        }
        Cmd::Read {
            json,
            cmd: ReadCmd::User {
                cmd: ReadUserCmd::Me,
            },
        } => {
            let fields = if json {
                "id,login,name,email"
            } else {
                "login,name,email"
            };
            let u = c.get("users/me", &[("fields", fields)])?;
            if json {
                print_json(&u)?;
                return Ok(());
            }
            println!("{}", user_line(&display_safe(u)));
        }
        Cmd::Read {
            json,
            cmd:
                ReadCmd::User {
                    cmd: ReadUserCmd::Ls { query, limit, skip },
                },
        } => {
            let fields = if json {
                "id,login,name,email"
            } else {
                "login,name"
            };
            let (top, skp) = (limit.to_string(), skip.to_string());
            let users = c.get(
                "users",
                &[
                    ("query", &query),
                    ("fields", fields),
                    ("$top", &top),
                    ("$skip", &skp),
                ],
            )?;
            let list = users.as_array().cloned().unwrap_or_default();
            if json {
                print_json(&users)?;
            } else {
                if list.is_empty() {
                    println!("no matches");
                }
                for u in list.iter().cloned().map(display_safe) {
                    println!(
                        "{}  {}",
                        u["login"].as_str().unwrap_or("?"),
                        u["name"].as_str().unwrap_or("")
                    );
                }
            }
            if list.len() == limit {
                eprintln!("{}", limit_hint(limit, skip));
            }
        }
        Cmd::Read {
            cmd:
                ReadCmd::Api {
                    path,
                    fields,
                    query,
                    top,
                    skip,
                    all,
                },
            ..
        } => {
            let params = api_params(fields.as_deref(), &query, top, skip)?;
            let refs: Vec<(&str, &str)> = params
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let path = path.trim_start_matches('/');
            let v = if all {
                c.get_all(path, &refs)?
            } else {
                c.get(path, &refs)?
            };
            if let Some(hint) = api_page_hint(&v, all, top) {
                eprintln!("{hint}");
            }
            println!("{}", serde_json::to_string_pretty(&v)?);
        }
        Cmd::Read {
            json,
            cmd:
                ReadCmd::Issue {
                    cmd: ReadIssueCmd::Open { id, print_only },
                },
        } => {
            let i = c.get(
                &format!("issues/{}", seg(&id)),
                &[("fields", "idReadable,summary")],
            )?;
            let rid = i["idReadable"].as_str().unwrap_or(&id);
            let summary = i["summary"].as_str().unwrap_or("");
            let url = c.web_url(rid);
            if json {
                print_json(&open_json(rid, summary, &url))?;
            } else {
                let t = Theme::detect();
                let (ids, link) = (t.id, t.url);
                let (rid, summary) = (sanitize_display(rid), sanitize_display(summary));
                anstream::println!("{ids}{rid}{ids:#}  {summary}");
                anstream::println!("{link}{url}{link:#}");
            }
            if should_launch_browser(
                print_only,
                json,
                agent_enabled(),
                std::io::stdout().is_terminal(),
            ) {
                launch_browser(&url);
            }
        }
        // Local-only commands handled in `run_local` before the client resolves.
        Cmd::Completions { .. }
        | Cmd::Read {
            cmd: ReadCmd::QueryHelp,
            ..
        }
        | Cmd::Read {
            cmd: ReadCmd::Server { .. },
            ..
        }
        | Cmd::Write {
            cmd: WriteCmd::Update { .. },
        }
        | Cmd::Write {
            cmd: WriteCmd::Server { .. },
        } => unreachable!(),
    }
    maybe_print_update_notice();
    Ok(())
}

fn open_json(id: &str, summary: &str, url: &str) -> Value {
    json!({"idReadable": id, "summary": summary, "url": url})
}

fn should_launch_browser(print_only: bool, json: bool, agent: bool, stdout_tty: bool) -> bool {
    !print_only && !json && !agent && stdout_tty
}

fn browser_command(url: &str) -> (&'static str, Vec<String>) {
    if cfg!(target_os = "macos") {
        ("open", vec![url.to_string()])
    } else if cfg!(target_os = "windows") {
        (
            "cmd",
            vec!["/C".into(), "start".into(), String::new(), url.to_string()],
        )
    } else {
        ("xdg-open", vec![url.to_string()])
    }
}

fn launch_browser(url: &str) {
    let (prog, args) = browser_command(url);
    let spawned = std::process::Command::new(prog)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    if let Err(e) = spawned {
        eprintln!("# could not launch {prog} ({e}); open the URL above yourself");
    }
}

/// Rust ignores SIGPIPE at startup, which turns a closed pipe into an EPIPE panic.
#[cfg(unix)]
fn reset_sigpipe() {
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

#[cfg(not(unix))]
fn reset_sigpipe() {}

fn main() {
    reset_sigpipe();
    if let Err(e) = run() {
        eprintln!("error: {}", sanitize_display(&format!("{e:#}")));
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // ---- issue tags ----

    #[test]
    fn tags_render_when_present() {
        let i = json!({"tags": [{"name": "Blocked"}, {"name": "needs review"}]});
        assert_eq!(tag_names(&i), ["Blocked", "needs review"]);
    }

    #[test]
    fn tags_are_silent_when_absent() {
        for i in [
            json!({}),
            json!({"tags": []}),
            json!({"tags": [{"name": ""}]}),
        ] {
            assert!(tag_names(&i).is_empty());
        }
    }

    // ---- attachment file names ----

    #[test]
    fn safe_file_name_strips_traversal() {
        assert_eq!(safe_file_name("../../etc/passwd", "1-2"), "passwd");
        assert_eq!(safe_file_name("/etc/passwd", "1-2"), "passwd");
        assert_eq!(safe_file_name("..\\x", "1-2"), "x");
        assert_eq!(safe_file_name("C:\\dir\\report.pdf", "1-2"), "report.pdf");
    }

    #[test]
    fn safe_file_name_falls_back_to_id() {
        assert_eq!(safe_file_name("", "1-2"), "attachment-1-2");
        assert_eq!(safe_file_name(".", "1-2"), "attachment-1-2");
        assert_eq!(safe_file_name("..", "1-2"), "attachment-1-2");
        assert_eq!(safe_file_name("a/..", "1-2"), "attachment-1-2");
        assert_eq!(safe_file_name("dir/", "1-2"), "attachment-1-2");
        assert_eq!(safe_file_name("bad\nname", "1-2"), "attachment-1-2");
    }

    #[test]
    fn safe_file_name_prefixes_dotfiles_and_rejects_bidi() {
        assert_eq!(safe_file_name(".envrc", "1-2"), "_.envrc");
        assert_eq!(safe_file_name("dir/.bashrc", "1-2"), "_.bashrc");
        assert_eq!(safe_file_name("a\u{202e}gpj.exe", "1-2"), "attachment-1-2");
        assert_eq!(safe_file_name("a\u{1b}[2J", "1-2"), "attachment-1-2");
    }

    #[test]
    fn sanitize_display_escapes_terminal_controls() {
        assert!(matches!(
            sanitize_display("plain\ttext\nnext"),
            std::borrow::Cow::Borrowed(_)
        ));
        assert_eq!(sanitize_display("a\u{1b}[2Kb"), "a\\x1b[2Kb");
        assert_eq!(
            sanitize_display("\u{1b}]52;c;aGk=\u{7}"),
            "\\x1b]52;c;aGk=\\x07"
        );
        assert_eq!(sanitize_display("x\u{9b}31m\u{7f}"), "x\\x9b31m\\x7f");
        assert_eq!(sanitize_display("ab\u{202e}cd"), "ab\\u{202e}cd");
        assert_eq!(
            sanitize_display("line\r\nnext\rover"),
            "line\nnext\\x0dover"
        );
    }

    #[test]
    fn display_safe_cleans_nested_strings_only() {
        let v = display_safe(json!({
            "summary": "s\u{1b}[1A",
            "n": 5,
            "tags": [{"name": "t\u{7}"}],
        }));
        assert_eq!(
            v,
            json!({"summary": "s\\x1b[1A", "n": 5, "tags": [{"name": "t\\x07"}]})
        );
    }

    #[test]
    fn create_new_file_never_replaces_existing_files() {
        let dir = scratch_dir("create-new-file");
        std::fs::write(dir.join("Makefile"), "keep").unwrap();
        let (_, p) = create_new_file(&dir, "Makefile", "1-9").unwrap().unwrap();
        assert_eq!(p, dir.join("Makefile-1-9"));
        assert!(create_new_file(&dir, "Makefile", "1-9").unwrap().is_none());
        assert_eq!(
            std::fs::read_to_string(dir.join("Makefile")).unwrap(),
            "keep"
        );
        let (_, p) = create_new_file(&dir, "new.txt", "1-9").unwrap().unwrap();
        assert_eq!(p, dir.join("new.txt"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn server_help_matches_resolution_order() {
        let cmd = Cli::command();
        let help = cmd
            .get_arguments()
            .find(|a| a.get_id() == "server")
            .and_then(|a| a.get_help())
            .map(|h| h.to_string())
            .unwrap();
        assert!(help.contains("overrides YOUTRACK_URL"), "{help}");
        let mut all = vec![];
        help_strings(&Cli::command(), &mut all);
        assert!(all.iter().all(|h| !h.contains("still take precedence")));
    }

    #[test]
    fn safe_file_name_keeps_normal_names() {
        assert_eq!(safe_file_name("report.pdf", "1-2"), "report.pdf");
        assert_eq!(safe_file_name("my file (1).png", "1-2"), "my file (1).png");
    }

    #[test]
    fn header_quote_escapes_and_strips() {
        assert_eq!(header_quote("plain.txt"), "plain.txt");
        assert_eq!(header_quote("a\"b.txt"), "a\\\"b.txt");
        assert_eq!(header_quote("a\\b.txt"), "a\\\\b.txt");
        assert_eq!(header_quote("a\r\nb.txt"), "ab.txt");
    }

    // ---- comment visibility ----

    #[test]
    fn visibility_marker_unlimited_is_empty() {
        assert_eq!(
            visibility_marker(&json!({"$type": "UnlimitedVisibility"})),
            ""
        );
        assert_eq!(visibility_marker(&Value::Null), "");
    }

    #[test]
    fn visibility_marker_limited_lists_users_and_groups() {
        let vis = json!({
            "$type": "LimitedVisibility",
            "permittedUsers": [{"login": "alice"}],
            "permittedGroups": [{"name": "devs"}]
        });
        assert_eq!(
            visibility_marker(&vis),
            " [locked: users=alice; groups=devs]"
        );
    }

    #[test]
    fn visibility_payload_public_is_unlimited() {
        assert_eq!(
            visibility_payload(true, &[], &[]),
            json!({"$type": "UnlimitedVisibility"})
        );
    }

    #[test]
    fn visibility_payload_groups_and_users() {
        assert_eq!(
            visibility_payload(false, &["3-1".into()], &["1-2".into(), "1-3".into()]),
            json!({
                "$type": "LimitedVisibility",
                "permittedGroups": [{"id": "3-1"}],
                "permittedUsers": [{"id": "1-2"}, {"id": "1-3"}]
            })
        );
        assert_eq!(
            visibility_payload(false, &["3-1".into()], &[]),
            json!({"$type": "LimitedVisibility", "permittedGroups": [{"id": "3-1"}]})
        );
    }

    #[test]
    fn comment_visibility_requires_one_flag_and_rejects_public_with_group() {
        assert!(
            Cli::try_parse_from(["yt", "write", "issue", "comment-visibility", "X-1", "4-2"])
                .is_err()
        );
        assert!(Cli::try_parse_from([
            "yt",
            "write",
            "issue",
            "comment-visibility",
            "X-1",
            "4-2",
            "--public",
            "--group",
            "devs"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "yt",
            "write",
            "issue",
            "comment-visibility",
            "X-1",
            "4-2",
            "--public"
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "yt",
            "write",
            "issue",
            "comment-visibility",
            "X-1",
            "4-2",
            "--group",
            "devs",
            "--user",
            "alice",
            "--user",
            "bob"
        ])
        .is_ok());
    }

    #[test]
    fn visible_projects_hides_archived_unless_all() {
        let projects = json!([
            {"shortName": "A", "archived": false},
            {"shortName": "B", "archived": true},
            {"shortName": "C"}
        ]);
        let names = |all| -> Vec<String> {
            visible_projects(&projects, all)
                .iter()
                .map(|p| p["shortName"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(names(false), ["A", "C"]);
        assert_eq!(names(true), ["A", "B", "C"]);
        assert!(visible_projects(&json!(null), true).is_empty());
    }

    #[test]
    fn project_edit_body_sets_only_given_fields() {
        assert_eq!(project_edit_body(None, None, None, None), None);
        assert_eq!(
            project_edit_body(Some("Demo App"), None, None, None),
            Some(json!({"name": "Demo App"}))
        );
        assert_eq!(
            project_edit_body(Some("N"), Some("D"), Some("1-2"), Some(false)),
            Some(
                json!({"name": "N", "description": "D", "leader": {"id": "1-2"}, "archived": false})
            )
        );
        assert_eq!(
            project_edit_body(None, Some(""), None, Some(true)),
            Some(json!({"description": "", "archived": true}))
        );
    }

    #[test]
    fn project_line_prints_short_and_name() {
        assert_eq!(
            project_line(&json!({"shortName": "DEMO", "name": "Demo App"})),
            "DEMO  Demo App"
        );
        assert_eq!(project_line(&json!({})), "?  ");
    }

    #[test]
    fn project_edit_flags() {
        assert!(Cli::try_parse_from(["yt", "write", "project", "edit", "DEMO"]).is_err());
        assert!(Cli::try_parse_from([
            "yt",
            "write",
            "project",
            "edit",
            "DEMO",
            "--archived",
            "true"
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "yt",
            "write",
            "project",
            "edit",
            "DEMO",
            "--name",
            "N",
            "--description",
            "D",
            "--leader",
            "alice",
            "--archived",
            "true"
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "yt",
            "write",
            "project",
            "edit",
            "DEMO",
            "--archived",
            "yes"
        ])
        .is_err());
        assert!(Cli::try_parse_from(["yt", "write", "project", "edit"]).is_err());
    }

    #[test]
    fn user_ls_and_project_ls_flags() {
        assert!(Cli::try_parse_from(["yt", "read", "user", "ls", "bob"]).is_ok());
        assert!(Cli::try_parse_from(["yt", "read", "user", "ls", "bob", "-n", "50"]).is_ok());
        assert!(Cli::try_parse_from(["yt", "read", "user", "ls", "bob", "--limit", "x"]).is_err());
        assert!(Cli::try_parse_from(["yt", "read", "project", "ls"]).is_ok());
        assert!(Cli::try_parse_from(["yt", "read", "project", "ls", "--all"]).is_ok());
    }

    #[test]
    fn comment_create_visibility_flags_optional_but_exclusive() {
        assert!(Cli::try_parse_from(["yt", "write", "issue", "comment", "X-1", "hi"]).is_ok());
        assert!(Cli::try_parse_from([
            "yt", "write", "issue", "comment", "X-1", "hi", "--group", "devs"
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "yt", "write", "issue", "comment", "X-1", "hi", "--public", "--user", "alice"
        ])
        .is_err());
    }

    #[test]
    fn comment_edit_takes_optional_text_and_delete_takes_none() {
        assert!(
            Cli::try_parse_from(["yt", "write", "issue", "comment-edit", "X-1", "4-2"]).is_ok()
        );
        assert!(
            Cli::try_parse_from(["yt", "write", "issue", "comment-edit", "X-1", "4-2", "new"])
                .is_ok()
        );
        assert!(Cli::try_parse_from(["yt", "write", "issue", "comment-edit", "X-1"]).is_err());
        assert!(
            Cli::try_parse_from(["yt", "write", "issue", "comment-delete", "X-1", "4-2"]).is_ok()
        );
        assert!(Cli::try_parse_from([
            "yt",
            "write",
            "issue",
            "comment-delete",
            "X-1",
            "4-2",
            "--permanent"
        ])
        .is_ok());
        assert!(Cli::try_parse_from(["yt", "write", "issue", "comment-delete", "X-1"]).is_err());
        assert!(Cli::try_parse_from([
            "yt",
            "write",
            "issue",
            "comment-delete",
            "X-1",
            "4-2",
            "extra"
        ])
        .is_err());
    }

    // ---- json output mode ----

    fn read_json_flag(args: &[&str]) -> bool {
        match Cli::try_parse_from(args).unwrap().cmd {
            Cmd::Read { json, .. } => json,
            _ => panic!("not a read command"),
        }
    }

    #[test]
    fn json_flag_is_global_on_read_subtree() {
        assert!(read_json_flag(&[
            "yt",
            "read",
            "issue",
            "ls",
            "--json",
            "project: DEMO"
        ]));
        assert!(read_json_flag(&[
            "yt", "read", "--json", "issue", "comments", "DEMO-1"
        ]));
        assert!(read_json_flag(&["yt", "read", "project", "ls", "--json"]));
        assert!(read_json_flag(&[
            "yt", "read", "user", "ls", "alice", "--json"
        ]));
        assert!(!read_json_flag(&[
            "yt",
            "read",
            "issue",
            "ls",
            "project: DEMO"
        ]));
        assert!(read_json_flag(&["yt", "read", "api", "tags", "--json"]));
    }

    #[test]
    fn json_flag_parses_on_show_flags_server_ls_and_query_help() {
        assert!(read_json_flag(&[
            "yt", "read", "--json", "issue", "show", "DEMO-1", "-c", "--pr"
        ]));
        assert!(read_json_flag(&["yt", "read", "--json", "server", "ls"]));
        assert!(read_json_flag(&["yt", "read", "query-help", "--json"]));
    }

    #[test]
    fn show_json_adds_links_and_optional_sections() {
        let issue = json!({"id": "2-1", "idReadable": "DEMO-1"});
        let links = vec![json!({"id": "l1", "issues": [{"idReadable": "DEMO-2"}]})];
        let bare = show_json(issue.clone(), links.clone(), None, None);
        assert_eq!(bare["idReadable"], "DEMO-1");
        assert_eq!(bare["links"][0]["id"], "l1");
        assert!(bare.get("comments").is_none());
        assert!(bare.get("pullRequests").is_none());

        let prs = vec![
            ("OPEN".to_string(), Some("https://x/pr/1".to_string())),
            ("MERGED".to_string(), None),
        ];
        let full = show_json(
            issue,
            links,
            Some(json!([{"id": "c1", "text": "hi"}])),
            Some(&prs),
        );
        assert_eq!(full["comments"][0]["text"], "hi");
        assert_eq!(
            full["pullRequests"],
            json!([
                {"state": "OPEN", "url": "https://x/pr/1"},
                {"state": "MERGED", "url": null}
            ])
        );
    }

    #[test]
    fn desc_and_summary_accept_leading_hyphen() {
        for argv in [
            &[
                "yt",
                "write",
                "issue",
                "new",
                "X",
                "s",
                "-d",
                "-f is a flag",
            ][..],
            &[
                "yt", "write", "issue", "edit", "X-1", "-s", "- item", "-d", "--x",
            ][..],
            &["yt", "write", "issue", "new", "X", "-0 offset bug"][..],
            &[
                "yt",
                "write",
                "issue",
                "comment",
                "X-1",
                "- fixed\n- added test",
            ][..],
            &[
                "yt", "write", "issue", "comment", "X-1", "- item", "--public",
            ][..],
            &[
                "yt",
                "write",
                "issue",
                "comment-edit",
                "X-1",
                "4-1",
                "- item",
            ][..],
            &[
                "yt",
                "write",
                "issue",
                "cmd",
                "State Fixed",
                "X-1",
                "-m",
                "- done",
            ][..],
        ] {
            assert!(Cli::try_parse_from(argv).is_ok(), "{argv:?}");
        }
        let cli = Cli::try_parse_from([
            "yt", "write", "issue", "comment", "X-1", "- item", "--public",
        ])
        .unwrap();
        let Cmd::Write {
            cmd:
                WriteCmd::Issue {
                    cmd: WriteIssueCmd::Comment { text, public, .. },
                },
        } = cli.cmd
        else {
            panic!("not a comment");
        };
        assert_eq!(text.as_deref(), Some("- item"));
        assert!(public);
    }

    #[test]
    fn pick_project_prefers_exact_short_name_and_rejects_ambiguity() {
        let ps = json!([
            {"id": "0-2", "shortName": "INF", "name": "Ops"},
            {"id": "0-1", "shortName": "OPS", "name": "Platform"},
            {"id": "0-3", "shortName": "ops2", "name": "Platform"},
        ]);
        assert_eq!(pick_project(&ps, "ops").unwrap().1, "OPS");
        assert_eq!(pick_project(&ps, "OPS").unwrap().1, "OPS");
        assert_eq!(pick_project(&ps, "inf").unwrap().0, "0-2");
        let e = pick_project(&ps, "platform").unwrap_err().to_string();
        assert!(
            e.contains("ambiguous") && e.contains("OPS (Platform)") && e.contains("ops2"),
            "{e}"
        );
        assert!(pick_project(&ps, "nope")
            .unwrap_err()
            .to_string()
            .contains("not found"));
        let ps = json!([
            {"id": "0-1", "shortName": "Ab", "name": "x"},
            {"id": "0-2", "shortName": "AB", "name": "y"},
        ]);
        assert_eq!(pick_project(&ps, "AB").unwrap().0, "0-2");
        assert!(pick_project(&ps, "ab").is_err());
    }

    #[test]
    fn pick_tag_prefers_exact_case_then_own_tag() {
        let tags = json!([
            {"id": "6-1", "name": "review", "owner": {"login": "bob"}},
            {"id": "6-2", "name": "review", "owner": {"login": "me"}},
            {"id": "6-3", "name": "Solo", "owner": {"login": "bob"}},
            {"id": "6-4", "name": "Case", "owner": {"login": "bob"}},
            {"id": "6-5", "name": "case", "owner": {"login": "me"}},
        ]);
        assert_eq!(pick_tag(&tags, "solo", None), Ok("6-3".into()));
        assert_eq!(pick_tag(&tags, "review", None), Err(TagPick::Ambiguous));
        assert_eq!(pick_tag(&tags, "review", Some("me")), Ok("6-2".into()));
        assert_eq!(
            pick_tag(&tags, "review", Some("eve")),
            Err(TagPick::Ambiguous)
        );
        assert_eq!(pick_tag(&tags, "Case", None), Ok("6-4".into()));
        assert_eq!(pick_tag(&tags, "CASE", Some("me")), Ok("6-5".into()));
        assert_eq!(pick_tag(&tags, "nope", None), Err(TagPick::Missing));
        let e = TagPick::Ambiguous.into_error(&tags, "review").to_string();
        assert!(e.contains("owner bob") && e.contains("owner me"), "{e}");
    }

    #[test]
    fn server_auth_token_is_optional() {
        assert!(Cli::try_parse_from(["yt", "write", "server", "auth", "https://x"]).is_ok());
        assert!(
            Cli::try_parse_from(["yt", "write", "server", "auth", "https://x", "-", "n"]).is_ok()
        );
        assert_eq!(read_token(Some(" perm-1 ")).unwrap(), "perm-1");
    }

    #[test]
    fn zero_limit_is_rejected() {
        for argv in [
            ["yt", "read", "issue", "ls", "project: X", "-n", "0"],
            ["yt", "read", "user", "ls", "bob", "-n", "0"],
        ] {
            assert!(Cli::try_parse_from(argv).is_err(), "{argv:?}");
        }
        assert!(
            Cli::try_parse_from(["yt", "read", "issue", "ls", "project: X", "-n", "1"]).is_ok()
        );
    }

    #[test]
    fn user_line_skips_empty_fields() {
        assert_eq!(
            user_line(&json!({"login": "a", "name": "A B", "email": "a@x"})),
            "a  A B  a@x"
        );
        assert_eq!(
            user_line(&json!({"login": "claude", "name": "claude", "email": ""})),
            "claude  claude"
        );
        assert_eq!(user_line(&json!({"login": "bot"})), "bot");
        assert_eq!(user_line(&json!({})), "?");
    }

    #[test]
    fn servers_json_marks_default_and_omits_token() {
        let mut cfg = Config::default();
        cfg.servers
            .insert("a".into(), ("https://a.example".into(), "secret-a".into()));
        cfg.servers
            .insert("b".into(), ("https://b.example".into(), "secret-b".into()));
        cfg.default = Some("b".into());
        let v = servers_json(&cfg);
        assert_eq!(
            v,
            json!([
                {"name": "a", "url": "https://a.example", "default": false},
                {"name": "b", "url": "https://b.example", "default": true}
            ])
        );
        assert!(!v.to_string().contains("secret"));
        assert_eq!(servers_json(&Config::default()), json!([]));
    }

    #[test]
    fn json_flag_rejected_on_write_subtree() {
        assert!(
            Cli::try_parse_from(["yt", "write", "issue", "tag", "X-1", "t", "--json"]).is_err()
        );
    }

    #[test]
    fn json_field_sets_include_ids() {
        for f in [
            LIST_FIELDS_JSON,
            ISSUE_FIELDS_JSON,
            COMMENT_FIELDS_JSON,
            LINK_FIELDS_JSON,
        ] {
            assert!(f.starts_with("id,"), "{f} must start with id");
        }
        assert!(LIST_FIELDS_JSON.contains("idReadable"));
        assert!(ISSUE_FIELDS_JSON.contains("idReadable"));
        assert!(COMMENT_FIELDS_JSON.contains("visibility($type"));
        for f in [COMMENT_FIELDS, COMMENT_FIELDS_JSON] {
            assert!(f.contains("deleted"), "{f} must request deleted");
        }
    }

    // ---- URL normalization ----

    #[test]
    fn normalize_base_appends_api() {
        assert_eq!(
            normalize_base("https://yt.example.com"),
            "https://yt.example.com/api"
        );
    }

    #[test]
    fn normalize_base_strips_trailing_slash() {
        assert_eq!(
            normalize_base("https://yt.example.com/"),
            "https://yt.example.com/api"
        );
    }

    #[test]
    fn normalize_base_strips_multiple_trailing_slashes() {
        assert_eq!(
            normalize_base("https://yt.example.com///"),
            "https://yt.example.com/api"
        );
    }

    #[test]
    fn normalize_base_keeps_existing_api_suffix() {
        assert_eq!(
            normalize_base("https://yt.example.com/api"),
            "https://yt.example.com/api"
        );
    }

    #[test]
    fn normalize_base_api_suffix_with_trailing_slash() {
        assert_eq!(
            normalize_base("https://yt.example.com/api/"),
            "https://yt.example.com/api"
        );
    }

    #[test]
    fn normalize_base_subpath_gets_api() {
        // a hosted instance under a subpath should still get /api appended
        assert_eq!(
            normalize_base("https://host/youtrack"),
            "https://host/youtrack/api"
        );
    }

    // ---- config: multi-server parsing ----

    #[test]
    fn config_parses_multi_server() {
        let cfg = Config::from_value(&json!({
            "default": "work",
            "servers": {
                "work": {"url": "https://work.example.com", "token": "wtok"},
                "home": {"url": "https://home.example.com", "token": "htok"},
            }
        }));
        assert_eq!(cfg.default.as_deref(), Some("work"));
        assert_eq!(cfg.servers.len(), 2);
        assert_eq!(
            cfg.servers.get("work"),
            Some(&("https://work.example.com".into(), "wtok".into()))
        );
        assert_eq!(
            cfg.servers.get("home"),
            Some(&("https://home.example.com".into(), "htok".into()))
        );
    }

    #[test]
    fn config_skips_incomplete_server_entries() {
        let cfg = Config::from_value(&json!({
            "servers": {
                "ok": {"url": "https://ok.example.com", "token": "t"},
                "notoken": {"url": "https://x.example.com"},
                "nourl": {"token": "t"},
            }
        }));
        assert_eq!(cfg.servers.len(), 1);
        assert!(cfg.servers.contains_key("ok"));
    }

    #[test]
    fn config_empty_value_is_empty() {
        let cfg = Config::from_value(&json!({}));
        assert!(cfg.default.is_none());
        assert!(cfg.servers.is_empty());
    }

    // ---- config: legacy flat-config migration ----

    #[test]
    fn config_migrates_legacy_flat_shape() {
        let cfg = Config::from_value(&json!({
            "url": "https://legacy.example.com",
            "token": "legacytok"
        }));
        assert_eq!(cfg.servers.len(), 1);
        assert_eq!(
            cfg.servers.get("default"),
            Some(&("https://legacy.example.com".into(), "legacytok".into()))
        );
        // legacy shape carries no explicit default
        assert!(cfg.default.is_none());
    }

    #[test]
    fn config_prefers_servers_over_legacy_keys() {
        // when both shapes are present, the modern `servers` block wins
        let cfg = Config::from_value(&json!({
            "url": "https://legacy.example.com",
            "token": "legacytok",
            "servers": {
                "main": {"url": "https://main.example.com", "token": "mtok"},
            }
        }));
        assert!(cfg.servers.contains_key("main"));
        assert!(!cfg.servers.contains_key("default"));
    }

    // ---- config: server selection (env-vs-config precedence + default) ----

    fn cfg_with(default: Option<&str>, names: &[&str]) -> Config {
        let mut servers = std::collections::BTreeMap::new();
        for n in names {
            servers.insert(
                (*n).to_string(),
                (format!("https://{n}"), format!("{n}tok")),
            );
        }
        Config {
            default: default.map(String::from),
            servers,
            ..Default::default()
        }
    }

    #[test]
    fn select_server_explicit_wins() {
        let cfg = cfg_with(Some("work"), &["work", "home"]);
        assert_eq!(cfg.select_server(Some("home")).unwrap(), "home");
    }

    #[test]
    fn select_server_falls_back_to_default() {
        let cfg = cfg_with(Some("work"), &["work", "home"]);
        assert_eq!(cfg.select_server(None).unwrap(), "work");
    }

    #[test]
    fn select_server_single_server_is_unambiguous() {
        let cfg = cfg_with(None, &["only"]);
        assert_eq!(cfg.select_server(None).unwrap(), "only");
    }

    #[test]
    fn select_server_ambiguous_without_default_errors() {
        let cfg = cfg_with(None, &["a", "b"]);
        assert!(cfg.select_server(None).is_err());
    }

    #[test]
    fn select_server_no_servers_errors() {
        let cfg = cfg_with(None, &[]);
        assert!(cfg.select_server(None).is_err());
    }

    // Env-vs-config precedence: when both env vars are set and no --server is
    // passed, Client::resolve uses the env values directly and never touches the
    // config file. We exercise that branch with a custom-URL env to also cover
    // normalization end-to-end. (Set/remove env in one test to avoid cross-test
    // interference since env is process-global.)
    #[test]
    fn resolve_prefers_env_over_config() {
        std::env::set_var("YOUTRACK_URL", "https://env.example.com/");
        std::env::set_var("YOUTRACK_API_TOKEN", "envtok");
        let c = Client::resolve(None, false).unwrap();
        std::env::remove_var("YOUTRACK_URL");
        std::env::remove_var("YOUTRACK_API_TOKEN");
        assert_eq!(c.base, "https://env.example.com/api");
        assert_eq!(c.token, "envtok");
    }

    // ---- silent writes (muteUpdateNotifications) ----

    #[test]
    fn mute_notifications_flag_and_env() {
        // flag alone
        assert!(mute_notifications(true, None));
        // env values that enable
        assert!(mute_notifications(false, Some("1")));
        assert!(mute_notifications(false, Some("true")));
        // env off / absent / unrecognized
        assert!(!mute_notifications(false, None));
        assert!(!mute_notifications(false, Some("0")));
        assert!(!mute_notifications(false, Some("false")));
        assert!(!mute_notifications(false, Some("yes")));
        // flag wins over a disabling/absent env
        assert!(mute_notifications(true, Some("0")));
        assert!(mute_notifications(true, Some("false")));
    }

    // ---- agent mode ----

    #[test]
    fn agent_mode_flag_and_env() {
        // flag alone
        assert!(agent_mode(true, None));
        // env values that enable
        assert!(agent_mode(false, Some("1")));
        assert!(agent_mode(false, Some("true")));
        // env off / absent / unrecognized
        assert!(!agent_mode(false, None));
        assert!(!agent_mode(false, Some("0")));
        assert!(!agent_mode(false, Some("false")));
        assert!(!agent_mode(false, Some("yes")));
        assert!(!agent_mode(false, Some("")));
        // flag wins over a disabling/absent env
        assert!(agent_mode(true, Some("0")));
        assert!(agent_mode(true, Some("false")));
    }

    fn agent_flag(args: &[&str]) -> bool {
        Cli::try_parse_from(args).unwrap().agent
    }

    #[test]
    fn agent_flag_is_global() {
        assert!(agent_flag(&[
            "yt", "--agent", "read", "issue", "show", "DEMO-1"
        ]));
        assert!(agent_flag(&[
            "yt",
            "read",
            "issue",
            "ls",
            "--agent",
            "project: DEMO"
        ]));
        assert!(agent_flag(&[
            "yt", "write", "issue", "tag", "DEMO-1", "x", "--agent"
        ]));
        assert!(!agent_flag(&["yt", "read", "issue", "show", "DEMO-1"]));
    }

    // ---- ls / show rendering ----

    fn assigned() -> Value {
        json!({
            "idReadable": "YT-31",
            "summary": "do the thing",
            "tags": [{"name": "wave"}],
            "customFields": [
                {"name": "State", "value": {"name": "Open"}},
                {"name": "Priority", "value": {"name": "Normal"}},
                {"name": "Assignee", "value": {"login": "claude", "name": "Claude"}},
            ]
        })
    }

    fn unassigned() -> Value {
        json!({
            "idReadable": "YT-7",
            "summary": "nobody on this",
            "customFields": [
                {"name": "State", "value": {"name": "Fixed"}},
                {"name": "Priority", "value": {"name": "Critical"}},
                {"name": "Assignee", "value": null},
            ]
        })
    }

    fn render_ls(issues: &[Value]) -> Vec<String> {
        let cells: Vec<[String; 4]> = issues.iter().map(ls_cells).collect();
        let w = ls_widths(&cells);
        issues
            .iter()
            .zip(&cells)
            .map(|(i, c)| ls_line(i, c, &w, &Theme::plain()))
            .collect()
    }

    #[test]
    fn ls_shows_assignee_for_assigned_and_unassigned() {
        assert_eq!(
            render_ls(&[assigned(), unassigned()]),
            [
                "YT-31  Open   Normal    @claude  do the thing #wave",
                "YT-7   Fixed  Critical  -        nobody on this",
            ]
        );
    }

    #[test]
    fn ls_falls_back_when_fields_are_missing() {
        let bare = json!({"summary": "orphan"});
        assert_eq!(render_ls(&[bare]), ["?  -  -  -  orphan"]);
        // an empty summary leaves no trailing padding
        assert_eq!(
            render_ls(&[json!({"idReadable": "YT-1"})]),
            ["YT-1  -  -  -"]
        );
    }

    #[test]
    fn show_meta_always_reports_assignee() {
        let t = Theme::plain();
        assert_eq!(
            meta_line(&meta_pairs(&assigned()), &t),
            "State:Open  Priority:Normal  Assignee:claude  created:-  updated:-  tags:wave"
        );
        assert_eq!(
            meta_line(&meta_pairs(&unassigned()), &t),
            "State:Fixed  Priority:Critical  Assignee:-  created:-  updated:-"
        );
    }

    #[test]
    fn show_meta_omits_an_assignee_field_the_project_lacks() {
        let i = json!({
            "idReadable": "X-1",
            "customFields": [
                {"name": "State", "value": {"name": "Open"}},
                {"name": "Due Date", "value": null},
            ],
            "reporter": {"login": "bob"}
        });
        assert_eq!(
            meta_line(&meta_pairs(&i), &Theme::plain()),
            "State:Open  created:-  updated:-  by:bob"
        );
    }

    #[test]
    fn rich_theme_colours_ls_but_plain_theme_does_not() {
        let cells = [ls_cells(&assigned())];
        let w = ls_widths(&cells);
        let rich = ls_line(&assigned(), &cells[0], &w, &Theme::rich());
        assert!(rich.contains('\u{1b}'));
        assert!(!ls_line(&assigned(), &cells[0], &w, &Theme::plain()).contains('\u{1b}'));
    }

    #[test]
    fn resolved_and_open_states_style_differently() {
        assert!(is_resolved("Fixed"));
        assert!(is_resolved("Done"));
        assert!(!is_resolved("In Progress"));
        assert_ne!(state_style("Fixed"), state_style("Open"));
        assert_ne!(state_style("Open"), state_style("In Progress"));
    }

    #[test]
    fn seg_leaves_valid_ids_unchanged() {
        for id in ["DEMO-1", "0-12", "4-567", "a_b.c~Z9"] {
            assert_eq!(seg(id), id);
        }
    }

    #[test]
    fn seg_encodes_path_breaking_characters() {
        assert_eq!(seg("DEMO-1/comments"), "DEMO-1%2Fcomments");
        assert_eq!(seg("DEMO-1?x=1"), "DEMO-1%3Fx%3D1");
        assert_eq!(seg("DEMO-1#frag"), "DEMO-1%23frag");
        assert_eq!(seg("a b"), "a%20b");
        assert_eq!(seg("../x"), "..%2Fx");
        assert_eq!(seg("é"), "%C3%A9");
        assert_eq!(seg(""), "");
    }

    #[test]
    fn web_url_encodes_id() {
        let c = test_client(false);
        assert_eq!(c.web_url("DEMO-1"), "https://yt.example.com/issue/DEMO-1");
        assert_eq!(
            c.web_url("DEMO-1/x"),
            "https://yt.example.com/issue/DEMO-1%2Fx"
        );
    }

    #[test]
    fn half_env_warning_names_missing_var() {
        assert_eq!(half_env_warning(true, true), None);
        assert_eq!(half_env_warning(false, false), None);
        let w = half_env_warning(true, false).unwrap();
        assert!(
            w.starts_with("warning: YOUTRACK_API_TOKEN is not set"),
            "{w}"
        );
        assert!(!w.contains('\n'));
        let w = half_env_warning(false, true).unwrap();
        assert!(w.starts_with("warning: YOUTRACK_URL is not set"), "{w}");
    }

    fn test_client(silent: bool) -> Client {
        Client::new(
            "https://yt.example.com".into(),
            "t".into(),
            silent,
            (None, None),
        )
    }

    fn has_mute(params: &[(&str, &str)]) -> bool {
        params
            .iter()
            .any(|(k, v)| *k == "muteUpdateNotifications" && *v == "true")
    }

    #[test]
    fn silent_adds_param_to_mutating_requests() {
        assert!(has_mute(&query_params(true, "POST", &[])));
        assert!(has_mute(&query_params(true, "PUT", &[])));
        assert!(has_mute(&query_params(true, "DELETE", &[])));
        // existing params are preserved alongside the mute param
        let p = query_params(true, "POST", &[("fields", "idReadable")]);
        assert!(has_mute(&p));
        assert!(p.contains(&("fields", "idReadable")));
    }

    #[test]
    fn client_url_joins_base_and_path() {
        let c = test_client(false);
        assert_eq!(c.base, "https://yt.example.com/api");
        assert_eq!(
            c.url(&format!("issues/{}/comments", seg("DEMO-1"))),
            "https://yt.example.com/api/issues/DEMO-1/comments"
        );
        assert_eq!(
            c.url(&format!("issues/{}", seg("DEMO-1/comments"))),
            "https://yt.example.com/api/issues/DEMO-1%2Fcomments"
        );
    }

    #[test]
    fn http_agent_keeps_v2_behaviour() {
        let cfg = http_agent(None, None).config().clone();
        assert!(!cfg.http_status_as_error());
        assert!(cfg.proxy().is_none());
        assert_eq!(cfg.max_redirects(), 5);
        assert_eq!(
            cfg.timeouts().connect,
            Some(std::time::Duration::from_secs(30))
        );
    }

    #[test]
    fn http_agent_bounds_stalled_responses() {
        let t = http_agent(None, None).config().timeouts();
        assert_eq!(t.recv_response, Some(API_TIMEOUT));
        assert_eq!(t.recv_body, Some(API_TIMEOUT));
        assert_eq!(t.send_body, Some(API_TIMEOUT));
        assert_eq!(t.global, None);
        assert!(timeout_message(ureq::Timeout::RecvResponse).contains("60s"));
        assert!(timeout_message(ureq::Timeout::RecvResponse).contains("check before retrying"));
    }

    #[test]
    fn http_error_message_prefers_server_description() {
        assert_eq!(
            http_error_message(r#"{"error":"x","error_description":"Issue not found"}"#),
            "Issue not found"
        );
        assert_eq!(http_error_message(r#"{"error":"bad"}"#), "bad");
        assert_eq!(http_error_message("plain text"), "plain text");
        assert_eq!(http_error_message(""), "");
    }

    #[test]
    fn silent_off_omits_param() {
        assert!(!has_mute(&query_params(false, "POST", &[])));
        assert!(!has_mute(&query_params(false, "DELETE", &[])));
        assert_eq!(
            query_params(false, "POST", &[("fields", "id")]),
            vec![("fields", "id")]
        );
    }

    #[test]
    fn silent_never_touches_read_requests() {
        // GET is a read even under silent mode
        assert!(!has_mute(&query_params(true, "GET", &[])));
        assert!(!has_mute(&query_params(false, "GET", &[])));
    }

    // ---- compact output formatting helpers ----

    #[test]
    fn date_formats_epoch_millis() {
        // 2026-06-25 00:00:00 UTC
        assert_eq!(date(&json!(1_782_345_600_000i64)), "2026-06-25");
        // unix epoch
        assert_eq!(date(&json!(0i64)), "1970-01-01");
    }

    #[test]
    fn date_non_number_is_dash() {
        assert_eq!(date(&json!(null)), "-");
        assert_eq!(date(&json!("nope")), "-");
    }

    #[test]
    fn link_phrase_picks_direction() {
        let lt = json!({"sourceToTarget": "is required for", "targetToSource": "depends on"});
        let outward = json!({"direction": "OUTWARD", "linkType": lt});
        let inward = json!({"direction": "INWARD", "linkType": lt});
        let both = json!({"direction": "BOTH", "linkType": {"sourceToTarget": "relates to", "targetToSource": ""}});
        assert_eq!(link_phrase(&outward), "is required for");
        assert_eq!(link_phrase(&inward), "depends on");
        assert_eq!(link_phrase(&both), "relates to");
    }

    #[test]
    fn cf_value_picks_name() {
        assert_eq!(cf_value(&json!({"name": "Open"})).as_deref(), Some("Open"));
    }

    #[test]
    fn cf_value_prefers_login_over_name() {
        assert_eq!(
            cf_value(&json!({"login": "alice", "name": "Alice A"})).as_deref(),
            Some("alice")
        );
    }

    #[test]
    fn cf_value_joins_array() {
        let v = json!([{"name": "Bug"}, {"name": "Critical"}]);
        assert_eq!(cf_value(&v).as_deref(), Some("Bug,Critical"));
    }

    #[test]
    fn cf_value_empty_is_none() {
        assert_eq!(cf_value(&json!(null)), None);
        assert_eq!(cf_value(&json!([])), None);
        // an array of empties collapses to None
        assert_eq!(cf_value(&json!([null, null])), None);
    }

    #[test]
    fn cf_value_large_number_is_date() {
        // numbers above the threshold are treated as epoch-millis dates
        assert_eq!(
            cf_value(&json!(1_782_345_600_000i64)).as_deref(),
            Some("2026-06-25")
        );
    }

    #[test]
    fn cf_value_small_number_is_plain() {
        assert_eq!(cf_value(&json!(42)).as_deref(), Some("42"));
    }

    #[test]
    fn cf_get_matches_case_insensitively() {
        let issue = json!({
            "customFields": [
                {"name": "State", "value": {"name": "Open"}},
                {"name": "Priority", "value": {"name": "Critical"}},
            ]
        });
        assert_eq!(cf_get(&issue, "state").as_deref(), Some("Open"));
        assert_eq!(cf_get(&issue, "PRIORITY").as_deref(), Some("Critical"));
        assert_eq!(cf_get(&issue, "Assignee"), None);
    }

    #[test]
    fn issue_cf_entry_user_me_falls_back_to_commands() {
        assert!(issue_cf_entry("Assignee", "SingleUserIssueCustomField", "me").is_none());
        assert!(issue_cf_entry("Assignee", "SingleUserIssueCustomField", "alice").is_some());
    }

    #[test]
    fn issue_cf_entry_command_syntax_falls_back_to_commands() {
        assert!(issue_cf_entry("State", "StateIssueCustomField", "{In Progress}").is_none());
        assert!(
            issue_cf_entry("Priority", "SingleEnumIssueCustomField", "{Show-stopper}").is_none()
        );
        assert!(issue_cf_entry("Assignee", "SingleUserIssueCustomField", "Unassigned").is_none());
        assert!(issue_cf_entry("Assignee", "SingleUserIssueCustomField", "-").is_none());
        assert!(
            issue_cf_entry("Fix versions", "MultiVersionIssueCustomField", "1.0 2.0").is_none()
        );
        assert!(issue_cf_entry("Fix versions", "MultiVersionIssueCustomField", "1.0").is_some());
        assert!(issue_cf_entry("State", "StateIssueCustomField", "In Progress").is_some());
    }

    #[test]
    fn issue_cf_entry_single_enum() {
        assert_eq!(
            issue_cf_entry("Priority", "SingleEnumIssueCustomField", "Critical"),
            Some(json!({
                "name": "Priority",
                "$type": "SingleEnumIssueCustomField",
                "value": {"name": "Critical"}
            }))
        );
    }

    #[test]
    fn issue_cf_entry_state_and_multi_and_user() {
        // state is always single, object value
        assert_eq!(
            issue_cf_entry("State", "StateIssueCustomField", "In Progress"),
            Some(json!({
                "name": "State",
                "$type": "StateIssueCustomField",
                "value": {"name": "In Progress"}
            }))
        );
        // multi wraps the value in an array and uses the Multi* type
        assert_eq!(
            issue_cf_entry("Tags", "MultiEnumIssueCustomField", "backend"),
            Some(json!({
                "name": "Tags",
                "$type": "MultiEnumIssueCustomField",
                "value": [{"name": "backend"}]
            }))
        );
        // user fields key on login
        assert_eq!(
            issue_cf_entry("Assignee", "SingleUserIssueCustomField", "shoko"),
            Some(json!({
                "name": "Assignee",
                "$type": "SingleUserIssueCustomField",
                "value": {"login": "shoko"}
            }))
        );
    }

    #[test]
    fn issue_cf_entry_scalars_and_unsupported() {
        // integer parses to a JSON number
        assert_eq!(
            issue_cf_entry("Estimation", "SimpleIssueCustomField", "5"),
            Some(json!({"name": "Estimation", "$type": "SimpleIssueCustomField", "value": 5}))
        );
        // non-numeric into a simple field is kept as a string (server validates)
        assert_eq!(
            issue_cf_entry("Note", "SimpleIssueCustomField", "soon"),
            Some(json!({"name": "Note", "$type": "SimpleIssueCustomField", "value": "soon"}))
        );
        // dates fall back to the command endpoint
        assert_eq!(
            issue_cf_entry("Due Date", "DateIssueCustomField", "2026-07-03"),
            None
        );
        // empty value -> None
        assert_eq!(
            issue_cf_entry("Priority", "SingleEnumIssueCustomField", "  "),
            None
        );
    }

    #[test]
    fn fieldtype_id_maps_to_issue_cf_type() {
        assert_eq!(
            fieldtype_id_to_cf_type("enum[1]"),
            Some("SingleEnumIssueCustomField")
        );
        assert_eq!(
            fieldtype_id_to_cf_type("user[*]"),
            Some("MultiUserIssueCustomField")
        );
        assert_eq!(
            fieldtype_id_to_cf_type("state[1]"),
            Some("StateIssueCustomField")
        );
        assert_eq!(
            fieldtype_id_to_cf_type("integer"),
            Some("SimpleIssueCustomField")
        );
        assert_eq!(fieldtype_id_to_cf_type("date"), None);
    }

    #[test]
    fn issue_ref_distinguishes_internal_vs_readable() {
        // internal ids are all-digit "N-M"
        assert_eq!(issue_ref("2-123"), json!({"id": "2-123"}));
        // readable ids (project-prefixed) use idReadable
        assert_eq!(issue_ref("DEMO-1"), json!({"idReadable": "DEMO-1"}));
    }

    // ---- pull-request extraction ----

    #[test]
    fn pr_changes_from_activities_reads_state_id() {
        // shape mirrors a live PullRequestChangeCategory response: state on
        // `state.id` (name is null), wrapped in each item's `added` array.
        let acts = json!([
            {"$type": "PullRequestChangeActivityItem",
             "added": [{"$type": "PullRequestChange", "state": {"id": "OPEN"}}]},
            {"$type": "PullRequestChangeActivityItem",
             "added": [{"$type": "PullRequestChange", "state": {"id": "MERGED"}, "url": "https://gh/pr/1"}]},
        ]);
        let changes = pr_changes_from_activities(&acts);
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0], ("OPEN".into(), None));
        assert_eq!(
            changes[1],
            ("MERGED".into(), Some("https://gh/pr/1".into()))
        );
    }

    #[test]
    fn pr_changes_from_activities_skips_stateless_and_non_array() {
        // an added entry without a state id is skipped; non-array inputs yield empty
        let acts = json!([{"added": [{"$type": "PullRequestChange"}]}]);
        assert!(pr_changes_from_activities(&acts).is_empty());
        assert!(pr_changes_from_activities(&json!([])).is_empty());
        assert!(pr_changes_from_activities(&json!(null)).is_empty());
    }

    #[test]
    fn has_merged_pr_matches_merged_case_insensitively() {
        let merged = vec![("merged".to_string(), None)];
        let open = vec![("OPEN".to_string(), None)];
        let declined = vec![("DECLINED".to_string(), None)];
        assert!(has_merged_pr(&merged));
        // not-merged states (incl. DECLINED) must not count
        assert!(!has_merged_pr(&open));
        assert!(!has_merged_pr(&declined));
        assert!(!has_merged_pr(&[]));
        // a PR that went OPEN -> MERGED still counts
        assert!(has_merged_pr(&[
            open[0].clone(),
            ("MERGED".to_string(), None)
        ]));
    }

    // ---- raw api passthrough ----

    #[test]
    fn api_params_assembles_all_kinds() {
        let params = api_params(
            Some("id,name"),
            &["customFields=State".into(), "query=project: DEMO".into()],
            Some(5),
            Some(10),
        )
        .unwrap();
        assert_eq!(
            params,
            vec![
                ("fields".to_string(), "id,name".to_string()),
                ("customFields".to_string(), "State".to_string()),
                ("query".to_string(), "project: DEMO".to_string()),
                ("$top".to_string(), "5".to_string()),
                ("$skip".to_string(), "10".to_string()),
            ]
        );
    }

    #[test]
    fn api_params_empty_inputs_yield_no_params() {
        assert!(api_params(None, &[], None, None).unwrap().is_empty());
    }

    #[test]
    fn api_params_query_value_may_contain_equals() {
        let params = api_params(None, &["a=b=c".into()], None, None).unwrap();
        assert_eq!(params, vec![("a".to_string(), "b=c".to_string())]);
    }

    #[test]
    fn api_params_rejects_query_without_equals() {
        assert!(api_params(None, &["noequals".into()], None, None).is_err());
    }

    fn fake_collection(total: usize) -> impl FnMut(usize, usize) -> Result<Value> {
        move |top, skip| Ok(json!((skip..total.min(skip + top)).collect::<Vec<_>>()))
    }

    #[test]
    fn paginate_fetches_past_the_first_page() {
        let mut calls = vec![];
        let mut inner = fake_collection(64);
        let all = paginate(42, |t, s| {
            calls.push((t, s));
            inner(t, s)
        })
        .unwrap();
        assert_eq!(all, (0..64).map(|i| json!(i)).collect::<Vec<_>>());
        assert_eq!(calls, [(42, 0), (42, 42)]);
    }

    #[test]
    fn paginate_exact_multiple_ends_on_empty_page() {
        let mut calls = 0;
        let mut inner = fake_collection(10);
        let all = paginate(5, |t, s| {
            calls += 1;
            inner(t, s)
        })
        .unwrap();
        assert_eq!(all.len(), 10);
        assert_eq!(calls, 3);
    }

    #[test]
    fn paginate_stops_when_server_ignores_top() {
        let mut calls = 0;
        let all = paginate(5, |_, _| {
            calls += 1;
            Ok(json!((0..7).collect::<Vec<_>>()))
        })
        .unwrap();
        assert_eq!(all.len(), 7);
        assert_eq!(calls, 1);
    }

    #[test]
    fn checksum_for_matches_exact_asset_only() {
        let sums = "aaa  xyz-yt-linux-amd64\nbbb  yt-linux-amd64\nccc *yt-darwin-arm64\n";
        assert_eq!(checksum_for(sums, "yt-linux-amd64").as_deref(), Some("bbb"));
        assert_eq!(
            checksum_for(sums, "yt-darwin-arm64").as_deref(),
            Some("ccc")
        );
        assert_eq!(checksum_for(sums, "yt-linux-arm64"), None);
    }

    #[test]
    fn unique_file_name_suffixes_duplicates() {
        let mut used = std::collections::HashSet::new();
        assert_eq!(
            unique_file_name("image.png".into(), "1-1", &mut used),
            "image.png"
        );
        assert_eq!(
            unique_file_name("image.png".into(), "1-2", &mut used),
            "image-1-2.png"
        );
        assert_eq!(
            unique_file_name("README".into(), "1-3", &mut used),
            "README"
        );
        assert_eq!(
            unique_file_name("README".into(), "1-4", &mut used),
            "README-1-4"
        );
    }

    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("yt-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    // ---- client certificates (mTLS) ----

    fn paths(cert: Option<&str>, key: Option<&str>) -> CertPaths {
        CertPaths {
            cert: cert.map(String::from),
            key: key.map(String::from),
            identity: None,
        }
    }

    fn identity(name: &str) -> CertPaths {
        CertPaths {
            identity: Some(name.into()),
            ..CertPaths::default()
        }
    }

    #[test]
    fn client_auth_picks_files_or_keychain() {
        let files = paths(Some("/c.pem"), Some("/k.pem"));
        assert_eq!(
            client_auth(None, None, None, Some(&files)).unwrap(),
            Some(ClientAuth::Files("/c.pem".into(), "/k.pem".into()))
        );
        assert_eq!(
            client_auth(None, None, None, Some(&identity("mbp1"))).unwrap(),
            Some(ClientAuth::Keychain("mbp1".into()))
        );
        assert_eq!(client_auth(None, None, None, None).unwrap(), None);
    }

    #[test]
    fn client_auth_env_identity_wins_and_empty_is_unset() {
        assert_eq!(
            client_auth(None, None, Some("env-id".into()), Some(&identity("cfg-id"))).unwrap(),
            Some(ClientAuth::Keychain("env-id".into()))
        );
        assert_eq!(
            client_auth(None, None, Some(String::new()), Some(&identity("cfg-id"))).unwrap(),
            Some(ClientAuth::Keychain("cfg-id".into()))
        );
    }

    #[test]
    fn client_auth_rejects_identity_with_files() {
        let e = client_auth(
            Some("/c".into()),
            Some("/k".into()),
            None,
            Some(&identity("mbp1")),
        )
        .unwrap_err();
        assert!(e.to_string().contains("not both"), "{e}");
        let both = CertPaths {
            identity: Some("mbp1".into()),
            ..paths(Some("/c"), Some("/k"))
        };
        assert!(client_auth(None, None, None, Some(&both)).is_err());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn keychain_identity_is_macos_only() {
        let e = keychain_tls("mbp1").unwrap_err().to_string();
        assert!(e.contains("macOS Keychain"), "{e}");
    }

    #[test]
    fn client_cert_paths_from_config() {
        let p = paths(Some("/c.pem"), Some("/k.pem"));
        assert_eq!(
            client_cert_paths(None, None, Some(&p)).unwrap(),
            Some(("/c.pem".into(), "/k.pem".into()))
        );
        assert_eq!(client_cert_paths(None, None, None).unwrap(), None);
    }

    #[test]
    fn client_cert_paths_env_wins_per_field() {
        let p = paths(Some("/c.pem"), Some("/k.pem"));
        assert_eq!(
            client_cert_paths(Some("/env-c.pem".into()), None, Some(&p)).unwrap(),
            Some(("/env-c.pem".into(), "/k.pem".into()))
        );
        assert_eq!(
            client_cert_paths(Some("/ec".into()), Some("/ek".into()), Some(&p)).unwrap(),
            Some(("/ec".into(), "/ek".into()))
        );
        assert_eq!(
            client_cert_paths(Some("/ec".into()), Some("/ek".into()), None).unwrap(),
            Some(("/ec".into(), "/ek".into()))
        );
    }

    #[test]
    fn client_cert_paths_empty_env_is_unset() {
        let p = paths(Some("/c.pem"), Some("/k.pem"));
        assert_eq!(
            client_cert_paths(Some(String::new()), Some(String::new()), Some(&p)).unwrap(),
            Some(("/c.pem".into(), "/k.pem".into()))
        );
    }

    #[test]
    fn client_cert_paths_half_set_errors() {
        let e = client_cert_paths(Some("/c".into()), None, None).unwrap_err();
        assert!(e.to_string().contains("YT_CLIENT_KEY"), "{e}");
        let e = client_cert_paths(None, None, Some(&paths(None, Some("/k")))).unwrap_err();
        assert!(e.to_string().contains("YT_CLIENT_CERT"), "{e}");
    }

    #[test]
    fn config_reads_and_saves_client_cert_keys() {
        let cfg = Config::from_value(&json!({
            "default": "home",
            "servers": {
                "home": {"url": "https://h", "token": "t",
                         "client_cert": "/c.pem", "client_key": "/k.pem"},
                "work": {"url": "https://w", "token": "u"},
                "mac": {"url": "https://m", "token": "v", "client_identity": "mbp1"}
            }
        }));
        assert_eq!(
            cfg.certs.get("home"),
            Some(&paths(Some("/c.pem"), Some("/k.pem")))
        );
        assert!(!cfg.certs.contains_key("work"));
        assert_eq!(cfg.certs.get("mac"), Some(&identity("mbp1")));
        let d = scratch_dir("cfg-certs");
        let path = d.join("yt/config.json");
        cfg.save_to(&path).unwrap();
        let back = Config::load_from(&path).unwrap();
        assert_eq!(back.certs, cfg.certs);
        assert_eq!(back.servers, cfg.servers);
        let _ = std::fs::remove_dir_all(&d);
    }

    const FAKE_CERT: &str = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
    const FAKE_KEY: &str = "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n";

    fn pem_files(tag: &str, cert: &str, key: &str) -> (std::path::PathBuf, String, String) {
        let d = scratch_dir(tag);
        let (c, k) = (d.join("c.pem"), d.join("k.pem"));
        std::fs::write(&c, cert).unwrap();
        std::fs::write(&k, key).unwrap();
        let s = |p: std::path::PathBuf| p.to_string_lossy().into_owned();
        (d, s(c), s(k))
    }

    #[test]
    fn load_client_cert_reads_chain_and_key() {
        let (d, c, k) = pem_files("pem-ok", &format!("{FAKE_CERT}{FAKE_CERT}"), FAKE_KEY);
        let cc = load_client_cert(&c, &k).unwrap();
        assert_eq!(cc.certs().len(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn load_client_cert_missing_files_name_the_path() {
        let (d, c, k) = pem_files("pem-missing", FAKE_CERT, FAKE_KEY);
        let e = format!(
            "{:#}",
            load_client_cert("/nonexistent/c.pem", &k).unwrap_err()
        );
        assert!(
            e.starts_with("reading client certificate /nonexistent/c.pem"),
            "{e}"
        );
        let e = format!(
            "{:#}",
            load_client_cert(&c, "/nonexistent/k.pem").unwrap_err()
        );
        assert!(
            e.starts_with("reading client key /nonexistent/k.pem"),
            "{e}"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn load_client_cert_rejects_wrong_or_empty_pem() {
        let (d, c, k) = pem_files("pem-wrong", FAKE_KEY, FAKE_CERT);
        let e = load_client_cert(&c, &k).unwrap_err().to_string();
        assert!(
            e.contains("no certificate found in client certificate"),
            "{e}"
        );
        let e = load_client_cert(&k, &k).unwrap_err().to_string();
        assert!(e.contains("no private key found in client key"), "{e}");
        std::fs::write(&c, "not pem at all").unwrap();
        let e = load_client_cert(&c, &k).unwrap_err().to_string();
        assert!(e.contains("no certificate found"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn load_client_cert_reports_invalid_pem() {
        let bad = "-----BEGIN CERTIFICATE-----\n!!!!\n-----END CERTIFICATE-----\n";
        let (d, c, k) = pem_files("pem-invalid", bad, FAKE_KEY);
        let e = load_client_cert(&c, &k).unwrap_err().to_string();
        assert!(e.contains("invalid PEM in client certificate"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn tls_hint_on_client_certificate_alerts() {
        let h = tls_hint("io: received fatal alert: CertificateRequired").unwrap();
        assert!(h.contains("YT_CLIENT_CERT"), "{h}");
        let h = tls_hint("rustls: received fatal alert: BadCertificate").unwrap();
        assert!(h.contains("rejected"), "{h}");
        assert!(tls_hint("io: invalid peer certificate: UnknownIssuer").is_none());
        assert!(tls_hint("io: Connection refused (os error 111)").is_none());
    }

    #[test]
    fn http_agent_carries_client_cert() {
        assert!(http_agent(None, None)
            .config()
            .tls_config()
            .client_cert()
            .is_none());
        let (d, c, k) = pem_files("pem-agent", FAKE_CERT, FAKE_KEY);
        let cc = load_client_cert(&c, &k).unwrap();
        let a = http_agent(Some(cc), None);
        assert!(a.config().tls_config().client_cert().is_some());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn config_load_missing_is_empty_but_unreadable_errors() {
        let d = scratch_dir("cfg-load");
        let cfg = Config::load_from(&d.join("absent.json")).unwrap();
        assert!(cfg.servers.is_empty());
        assert!(Config::load_from(&d).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn config_save_round_trips_with_private_mode() {
        let d = scratch_dir("cfg-save");
        let path = d.join("yt/config.json");
        let cfg = Config {
            default: Some("home".into()),
            servers: [(
                "home".to_string(),
                ("https://h.example.com".to_string(), "tok".to_string()),
            )]
            .into(),
            ..Default::default()
        };
        cfg.save_to(&path).unwrap();
        cfg.save_to(&path).unwrap();
        let back = Config::load_from(&path).unwrap();
        assert_eq!(back.default.as_deref(), Some("home"));
        assert_eq!(back.servers, cfg.servers);
        assert!(!path.with_extension("json.tmp").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn paginate_rejects_non_array() {
        assert!(paginate(5, |_, _| Ok(json!({"id": "x"}))).is_err());
    }

    #[test]
    fn api_page_hint_flags_full_default_page_only() {
        let page = |n: usize| json!(vec![0; n]);
        assert!(api_page_hint(&page(42), false, None).is_some());
        assert!(api_page_hint(&page(41), false, None).is_none());
        assert!(api_page_hint(&page(42), true, None).is_none());
        assert!(api_page_hint(&page(10), false, Some(10)).is_some());
        assert!(api_page_hint(&json!({"id": "x"}), false, None).is_none());
    }

    #[test]
    fn limit_hint_points_at_next_page() {
        assert!(limit_hint(20, 40).contains("--skip 60"));
    }

    #[test]
    fn ls_skip_and_api_all_parse() {
        let parse = |a: &[&str]| Cli::try_parse_from(a).is_ok();
        assert!(parse(&["yt", "read", "issue", "ls", "q", "--skip", "20"]));
        assert!(parse(&["yt", "read", "user", "ls", "bob", "--skip", "10"]));
        assert!(parse(&["yt", "read", "api", "tags", "--all"]));
        assert!(!parse(&[
            "yt", "read", "api", "tags", "--all", "--top", "5"
        ]));
    }

    // ---- self-update helpers ----

    #[test]
    fn parse_version_handles_prefix_and_suffix() {
        assert_eq!(parse_version("v0.6.1"), Some((0, 6, 1)));
        assert_eq!(parse_version("0.6.1"), Some((0, 6, 1)));
        assert_eq!(parse_version("1.2.3-rc1"), Some((1, 2, 3)));
        assert_eq!(parse_version("2.0"), Some((2, 0, 0)));
        assert_eq!(parse_version("nope"), None);
    }

    #[test]
    fn is_newer_compares_semver() {
        assert!(is_newer("0.7.0", "0.6.1"));
        assert!(is_newer("0.6.2", "0.6.1"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(!is_newer("0.6.1", "0.6.1"));
        assert!(!is_newer("0.6.0", "0.6.1"));
        // v-prefix tolerated on either side
        assert!(is_newer("v0.7.0", "0.6.1"));
        // unparseable => not newer (fail safe)
        assert!(!is_newer("garbage", "0.6.1"));
    }

    #[test]
    fn newest_semver_tag_skips_rolling_latest() {
        let releases = json!([
            {"tag_name": "latest"},
            {"tag_name": "v0.13.0"},
            {"tag_name": "v0.14.0"},
            {"tag_name": "v0.9.0"},
        ]);
        assert_eq!(
            newest_semver_tag(&releases),
            Some(("v0.14.0".into(), "0.14.0".into()))
        );
        assert_eq!(newest_semver_tag(&json!([{"tag_name": "latest"}])), None);
        assert_eq!(newest_semver_tag(&json!([])), None);
        assert_eq!(newest_semver_tag(&Value::Null), None);
    }

    #[test]
    fn content_type_maps_extensions() {
        assert_eq!(content_type("a.png"), "image/png");
        assert_eq!(content_type("a.JPG"), "image/jpeg");
        assert_eq!(content_type("a.jpeg"), "image/jpeg");
        assert_eq!(content_type("a.svg"), "image/svg+xml");
        assert_eq!(content_type("a.bin"), "application/octet-stream");
        assert_eq!(content_type("noext"), "application/octet-stream");
    }

    fn subcommand_paths(cmd: &clap::Command, prefix: &[String], out: &mut Vec<Vec<String>>) {
        for sub in cmd.get_subcommands() {
            let mut path = prefix.to_vec();
            path.push(sub.get_name().to_string());
            out.push(path.clone());
            subcommand_paths(sub, &path, out);
        }
    }

    fn help_strings(cmd: &clap::Command, out: &mut Vec<String>) {
        for s in [
            cmd.get_about(),
            cmd.get_long_about(),
            cmd.get_before_help(),
            cmd.get_after_help(),
        ]
        .into_iter()
        .flatten()
        {
            out.push(s.to_string());
        }
        for arg in cmd.get_arguments() {
            for s in [arg.get_help(), arg.get_long_help()].into_iter().flatten() {
                out.push(s.to_string());
            }
        }
        for sub in cmd.get_subcommands() {
            help_strings(sub, out);
        }
    }

    fn is_command_word(tok: &str) -> bool {
        !tok.is_empty() && tok.chars().all(|c| c.is_ascii_lowercase() || c == '-')
    }

    fn stale_yt_references(text: &str, paths: &[Vec<String>]) -> Vec<String> {
        let mut stale = Vec::new();
        for (idx, _) in text.match_indices("yt ") {
            let before = &text[..idx];
            if before.chars().last().is_some_and(|c| c.is_alphanumeric()) {
                continue;
            }
            let strict = matches!(
                before.trim_end_matches(' ').chars().last(),
                None | Some('`' | '"' | ':' | '\n')
            );
            let rest = &text[idx + 3..];
            let mut tokens: Vec<&str> = Vec::new();
            for seg in rest.split(' ') {
                let word = seg.trim_end_matches(|c: char| !c.is_ascii_lowercase() && c != '-');
                if !is_command_word(word) {
                    break;
                }
                tokens.push(word);
                if word.len() != seg.len() {
                    break;
                }
            }
            let is_top_level = tokens
                .first()
                .is_some_and(|t| paths.iter().any(|p| p.len() == 1 && p[0] == *t));
            if !strict && !is_top_level {
                continue;
            }
            let mut walked: Vec<String> = Vec::new();
            for tok in tokens {
                let candidate: Vec<String> = walked
                    .iter()
                    .cloned()
                    .chain(std::iter::once(tok.to_string()))
                    .collect();
                if paths.contains(&candidate) {
                    walked = candidate;
                } else if walked.is_empty()
                    || paths
                        .iter()
                        .any(|p| p.starts_with(&walked) && p.len() > walked.len())
                {
                    stale.push(format!(
                        "yt {}",
                        rest.split(['\n', '"', '`']).next().unwrap_or("").trim()
                    ));
                    break;
                } else {
                    break;
                }
            }
        }
        stale
    }

    fn missing_help(cmd: &clap::Command, prefix: &[String], out: &mut Vec<String>) {
        for arg in cmd.get_arguments() {
            if arg.get_help().is_none() && arg.get_long_help().is_none() {
                out.push(format!("{} <{}>", prefix.join(" "), arg.get_id()));
            }
        }
        for sub in cmd.get_subcommands() {
            let mut path = prefix.to_vec();
            path.push(sub.get_name().to_string());
            if sub.get_about().is_none() && sub.get_long_about().is_none() {
                out.push(path.join(" "));
            }
            missing_help(sub, &path, out);
        }
    }

    #[test]
    fn every_arg_and_subcommand_has_help() {
        let mut missing = Vec::new();
        missing_help(&Cli::command(), &["yt".to_string()], &mut missing);
        assert!(missing.is_empty(), "missing help text: {missing:?}");
    }

    #[test]
    fn yt_command_references_resolve_to_real_subcommands() {
        let cmd = Cli::command();
        let mut paths = Vec::new();
        subcommand_paths(&cmd, &[], &mut paths);
        assert!(paths.iter().any(|p| p == &["read", "issue", "ls"]));

        let mut texts = Vec::new();
        help_strings(&cmd, &mut texts);
        texts.push(QUERY_HELP.to_string());
        texts.push(include_str!("main.rs").to_string());

        let stale: Vec<String> = texts
            .iter()
            .flat_map(|t| stale_yt_references(t, &paths))
            .collect();
        assert!(stale.is_empty(), "stale command references: {stale:?}");
    }

    // ---- issue open ----

    #[test]
    fn open_reuses_the_show_web_url() {
        assert_eq!(
            test_client(false).web_url("DEMO-1"),
            "https://yt.example.com/issue/DEMO-1"
        );
    }

    #[test]
    fn open_json_carries_id_summary_url() {
        assert_eq!(
            open_json("DEMO-1", "a summary", "https://yt.example.com/issue/DEMO-1"),
            json!({
                "idReadable": "DEMO-1",
                "summary": "a summary",
                "url": "https://yt.example.com/issue/DEMO-1"
            })
        );
    }

    #[test]
    fn browser_launch_only_on_an_interactive_text_run() {
        assert!(should_launch_browser(false, false, false, true));
        assert!(!should_launch_browser(true, false, false, true));
        assert!(!should_launch_browser(false, true, false, true));
        assert!(!should_launch_browser(false, false, true, true));
        assert!(!should_launch_browser(false, false, false, false));
    }

    #[test]
    fn browser_command_targets_the_platform_opener() {
        let (prog, args) = browser_command("https://yt.example.com/issue/DEMO-1");
        let expected = if cfg!(target_os = "macos") {
            "open"
        } else if cfg!(target_os = "windows") {
            "cmd"
        } else {
            "xdg-open"
        };
        assert_eq!(prog, expected);
        assert_eq!(
            args.last().map(String::as_str),
            Some("https://yt.example.com/issue/DEMO-1")
        );
    }

    #[test]
    fn open_parses_with_and_without_print_only() {
        assert!(Cli::try_parse_from(["yt", "read", "issue", "open", "DEMO-1"]).is_ok());
        assert!(Cli::try_parse_from(["yt", "read", "issue", "open", "DEMO-1", "-p"]).is_ok());
        assert!(Cli::try_parse_from(["yt", "read", "issue", "open"]).is_err());
    }

    #[test]
    fn reference_documents_every_subcommand() {
        let cmd = Cli::command();
        let mut paths = Vec::new();
        subcommand_paths(&cmd, &[], &mut paths);
        let reference = include_str!("../docs/reference.md");
        let missing: Vec<String> = paths
            .iter()
            .filter(|p| p.last().map(|s| s.as_str()) != Some("help"))
            .map(|p| format!("yt {}", p.join(" ")))
            .filter(|s| !reference.contains(s.as_str()))
            .collect();
        assert!(missing.is_empty(), "docs/reference.md lacks: {missing:?}");
    }
}
