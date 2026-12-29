use anyhow::{Context, bail};
use sha2::{Digest, Sha256};
use std::path::Path;
use subtle::ConstantTimeEq;

const MIN_LENGTH: usize = 32;
/// `openssl rand -hex 16`, the weakest that is long enough, has fewer once in 20 million times
const MIN_DIFFERENT: usize = 7;

/// What a caller has to know. Only its hash is kept.
#[derive(Clone)]
pub struct AdminSecret([u8; 32]);

impl std::fmt::Debug for AdminSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AdminSecret")
    }
}

impl AdminSecret {
    /// Reads the secret from a file. Whitespace around it is ignored, a missing, empty or weak
    /// secret is an error. No error contains the secret.
    pub fn from_file(path: &Path) -> anyhow::Result<Self> {
        let path = path.display();
        let content = std::fs::read_to_string(path.to_string())
            .with_context(|| format!("Cannot read the secret of the admin API from {path}"))?;
        Self::new(content.trim()).with_context(|| {
            format!("The secret of the admin API in {path} is not usable, create one with `openssl rand -base64 32`")
        })
    }

    fn new(secret: &str) -> anyhow::Result<Self> {
        if secret.is_empty() {
            bail!("it is empty");
        }
        if !secret.bytes().all(|byte| byte.is_ascii_graphic()) {
            bail!("only visible ASCII characters without spaces are allowed");
        }
        if secret.len() < MIN_LENGTH {
            bail!("it is shorter than {MIN_LENGTH} characters");
        }
        let mut different = secret.as_bytes().to_vec();
        different.sort_unstable();
        different.dedup();
        if different.len() < MIN_DIFFERENT {
            bail!("it repeats too few different characters");
        }
        let secret = secret.as_bytes();
        // Also if the last time is cut off
        if (1..=secret.len() / 2).any(|n| secret[n..] == secret[..secret.len() - n]) {
            bail!("it repeats itself");
        }
        Ok(Self(Sha256::digest(secret).into()))
    }

    /// In constant time. The hashes also hide the length of the secret.
    pub(crate) fn matches(&self, candidate: &[u8]) -> bool {
        let candidate: [u8; 32] = Sha256::digest(candidate).into();
        self.0.ct_eq(&candidate).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random() -> String {
        format!("{}{}", uuid::Uuid::new_v4(), uuid::Uuid::new_v4())
    }

    #[test]
    fn weak_secrets_are_refused() {
        let short = &random()[..MIN_LENGTH - 1];
        for secret in [
            "",
            short,
            &"a".repeat(64),
            &"abcabc".repeat(10),
            &"password".repeat(4),
            &format!("{} {}", random(), random()),
            &format!("{}ü", random()),
        ] {
            let error = format!("{:#}", AdminSecret::new(secret).unwrap_err());
            assert!(secret.is_empty() || !error.contains(secret), "{error}");
        }
        AdminSecret::new(&random()[..MIN_LENGTH]).unwrap();
    }

    #[test]
    fn only_the_secret_matches() {
        let secret = random();
        let admin = AdminSecret::new(&secret).unwrap();
        assert!(admin.matches(secret.as_bytes()));
        for wrong in [
            String::new(),
            random(),
            secret[1..].to_owned(),
            format!("{secret}x"),
            secret.to_uppercase(),
        ] {
            assert!(!admin.matches(wrong.as_bytes()));
        }
        assert_eq!(format!("{admin:?}"), "AdminSecret");
    }
}
