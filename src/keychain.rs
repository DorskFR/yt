//! TLS client identity held in the macOS Keychain. ureq only accepts a client
//! key as DER, so it is handed a placeholder key; a wrapping rustls
//! `KeyProvider` swaps the placeholder for a signer that calls
//! `SecKeyCreateSignature`, and the private key never leaves the Keychain.

use rustls::SignatureScheme;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KeyKind {
    Rsa,
    EcP256,
    EcP384,
}

/// The key kind from `SecKeyCopyExternalRepresentation` of the public key:
/// PKCS#1 DER for RSA, an uncompressed X9.63 point for EC. Pure.
pub fn classify(public: &[u8]) -> Option<KeyKind> {
    match (public.first(), public.len()) {
        (Some(0x04), 65) => Some(KeyKind::EcP256),
        (Some(0x04), 97) => Some(KeyKind::EcP384),
        (Some(0x30), _) => Some(KeyKind::Rsa),
        _ => None,
    }
}

pub fn choose(kind: KeyKind, offered: &[SignatureScheme]) -> Option<SignatureScheme> {
    let ours: &[SignatureScheme] = match kind {
        KeyKind::Rsa => &[
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
        ],
        KeyKind::EcP256 => &[SignatureScheme::ECDSA_NISTP256_SHA256],
        KeyKind::EcP384 => &[SignatureScheme::ECDSA_NISTP384_SHA384],
    };
    ours.iter().copied().find(|s| offered.contains(s))
}

#[cfg(target_os = "macos")]
pub use imp::client_tls;

#[cfg(target_os = "macos")]
mod imp {
    use super::{choose, classify, KeyKind};
    use anyhow::{bail, Context, Result};
    use rustls::crypto::{CryptoProvider, KeyProvider};
    use rustls::pki_types::PrivateKeyDer;
    use rustls::sign::{Signer, SigningKey};
    use rustls::{Error, SignatureAlgorithm, SignatureScheme};
    use security_framework::identity::SecIdentity;
    use security_framework::item::{ItemClass, ItemSearchOptions, Limit, Reference, SearchResult};
    use security_framework::key::{Algorithm, SecKey};
    use std::sync::Arc;

    const PLACEHOLDER: &[u8] = b"yt-keychain-identity";
    const PLACEHOLDER_PEM: &[u8] =
        b"-----BEGIN PRIVATE KEY-----\neXQta2V5Y2hhaW4taWRlbnRpdHk=\n-----END PRIVATE KEY-----\n";
    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

    pub fn client_tls(name: &str) -> Result<(ureq::tls::ClientCert, Arc<CryptoProvider>)> {
        let identity = find_identity(name)?;
        let certificate = identity
            .certificate()
            .with_context(|| format!("reading the certificate of keychain identity '{name}'"))?;
        let cert = certificate.to_der();
        let key = identity
            .private_key()
            .with_context(|| format!("reading the key of keychain identity '{name}'"))?;
        // A login-keychain private key often cannot derive its public key; the
        // certificate's copy always exports.
        let public = certificate
            .public_key()
            .ok()
            .and_then(|k| k.external_representation())
            .with_context(|| format!("reading the public key of keychain identity '{name}'"))?;
        let kind = classify(public.bytes()).with_context(|| {
            format!("keychain identity '{name}' has a key type yt cannot sign with (RSA, EC P-256 and P-384 are supported)")
        })?;

        let base = rustls::crypto::ring::default_provider();
        let keys: &'static KeychainKeys = Box::leak(Box::new(KeychainKeys {
            key: Arc::new(KeychainKey { key, kind }),
            fallback: base.key_provider,
        }));
        let provider = CryptoProvider {
            key_provider: keys,
            ..base
        };
        let placeholder = ureq::tls::PrivateKey::from_pem(PLACEHOLDER_PEM)
            .context("building the keychain key placeholder")?;
        let chain = [ureq::tls::Certificate::from_der(&cert).to_owned()];
        Ok((
            ureq::tls::ClientCert::new_with_certs(&chain, placeholder),
            Arc::new(provider),
        ))
    }

    fn find_identity(name: &str) -> Result<SecIdentity> {
        let found = match ItemSearchOptions::new()
            .class(ItemClass::identity())
            .label(name)
            .load_refs(true)
            .limit(Limit::All)
            .search()
        {
            Ok(found) => found,
            Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => Vec::new(),
            Err(e) => return Err(e).context("searching the keychain for client identities"),
        };
        let mut ids: Vec<SecIdentity> = found
            .into_iter()
            .filter_map(|r| match r {
                SearchResult::Ref(Reference::Identity(i)) => Some(i),
                _ => None,
            })
            .collect();
        match ids.len() {
            1 => Ok(ids.remove(0)),
            0 => bail!("no keychain identity labelled '{name}': `security find-identity` lists them"),
            n => bail!("{n} keychain identities are labelled '{name}': delete the stale ones in Keychain Access"),
        }
    }

    #[derive(Debug)]
    struct KeychainKeys {
        key: Arc<KeychainKey>,
        fallback: &'static dyn KeyProvider,
    }

    impl KeyProvider for KeychainKeys {
        fn load_private_key(
            &self,
            der: PrivateKeyDer<'static>,
        ) -> Result<Arc<dyn SigningKey>, Error> {
            if der.secret_der() == PLACEHOLDER {
                Ok(self.key.clone())
            } else {
                self.fallback.load_private_key(der)
            }
        }
    }

    struct KeychainKey {
        key: SecKey,
        kind: KeyKind,
    }

    impl std::fmt::Debug for KeychainKey {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "KeychainKey({:?})", self.kind)
        }
    }

    impl SigningKey for KeychainKey {
        fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
            let scheme = choose(self.kind, offered)?;
            Some(Box::new(KeychainSigner {
                key: self.key.clone(),
                scheme,
            }))
        }

        fn algorithm(&self) -> SignatureAlgorithm {
            match self.kind {
                KeyKind::Rsa => SignatureAlgorithm::RSA,
                KeyKind::EcP256 | KeyKind::EcP384 => SignatureAlgorithm::ECDSA,
            }
        }
    }

    struct KeychainSigner {
        key: SecKey,
        scheme: SignatureScheme,
    }

    impl std::fmt::Debug for KeychainSigner {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "KeychainSigner({:?})", self.scheme)
        }
    }

    fn algorithm(scheme: SignatureScheme) -> Option<Algorithm> {
        Some(match scheme {
            SignatureScheme::RSA_PSS_SHA256 => Algorithm::RSASignatureMessagePSSSHA256,
            SignatureScheme::RSA_PSS_SHA384 => Algorithm::RSASignatureMessagePSSSHA384,
            SignatureScheme::RSA_PSS_SHA512 => Algorithm::RSASignatureMessagePSSSHA512,
            SignatureScheme::RSA_PKCS1_SHA256 => Algorithm::RSASignatureMessagePKCS1v15SHA256,
            SignatureScheme::RSA_PKCS1_SHA384 => Algorithm::RSASignatureMessagePKCS1v15SHA384,
            SignatureScheme::RSA_PKCS1_SHA512 => Algorithm::RSASignatureMessagePKCS1v15SHA512,
            SignatureScheme::ECDSA_NISTP256_SHA256 => Algorithm::ECDSASignatureMessageX962SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384 => Algorithm::ECDSASignatureMessageX962SHA384,
            _ => return None,
        })
    }

    impl Signer for KeychainSigner {
        fn sign(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
            let alg = algorithm(self.scheme).ok_or_else(|| {
                Error::General(format!("no keychain algorithm for {:?}", self.scheme))
            })?;
            self.key
                .create_signature(alg, message)
                .map_err(|e| Error::General(format!("keychain signature failed: {e}")))
        }

        fn scheme(&self) -> SignatureScheme {
            self.scheme
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_by_external_representation() {
        let mut p256 = vec![0x04];
        p256.extend([1u8; 64]);
        let mut p384 = vec![0x04];
        p384.extend([1u8; 96]);
        assert_eq!(classify(&p256), Some(KeyKind::EcP256));
        assert_eq!(classify(&p384), Some(KeyKind::EcP384));
        assert_eq!(classify(&[0x30, 0x82, 0x01, 0x0a]), Some(KeyKind::Rsa));
        assert_eq!(classify(&[0x04; 33]), None);
        assert_eq!(classify(&[]), None);
    }

    #[test]
    fn rsa_prefers_pss_and_falls_back_to_pkcs1() {
        use SignatureScheme as S;
        let tls13 = [
            S::ECDSA_NISTP256_SHA256,
            S::RSA_PSS_SHA384,
            S::RSA_PSS_SHA256,
        ];
        assert_eq!(choose(KeyKind::Rsa, &tls13), Some(S::RSA_PSS_SHA256));
        assert_eq!(
            choose(KeyKind::Rsa, &[S::RSA_PKCS1_SHA384]),
            Some(S::RSA_PKCS1_SHA384)
        );
        assert_eq!(choose(KeyKind::Rsa, &[S::ED25519]), None);
    }

    #[test]
    fn ec_signs_only_its_curve() {
        use SignatureScheme as S;
        let offered = [
            S::RSA_PSS_SHA256,
            S::ECDSA_NISTP384_SHA384,
            S::ECDSA_NISTP256_SHA256,
        ];
        assert_eq!(
            choose(KeyKind::EcP256, &offered),
            Some(S::ECDSA_NISTP256_SHA256)
        );
        assert_eq!(
            choose(KeyKind::EcP384, &offered),
            Some(S::ECDSA_NISTP384_SHA384)
        );
        assert_eq!(choose(KeyKind::EcP256, &[S::ECDSA_NISTP384_SHA384]), None);
    }
}
