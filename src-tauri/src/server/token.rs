use std::fs;
use std::io::Write;
use std::path::Path;

/// File name for the persisted bearer token inside the app config directory.
pub const TOKEN_FILE: &str = "ingest.token";

/// Generate a 256-bit hex bearer token from OS randomness.
pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("operating system randomness must be available");

    let mut token = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(token, "{byte:02x}");
    }
    token
}

/// Load the persisted token, creating a new one when missing or malformed.
///
/// The token lives in the app config directory rather than the vault so copying
/// a vault to another machine does not copy an authentication secret.
pub fn load_or_create_token(directory: impl AsRef<Path>) -> std::io::Result<String> {
    let directory = directory.as_ref();
    fs::create_dir_all(directory)?;

    let path = directory.join(TOKEN_FILE);
    if let Ok(existing) = fs::read_to_string(&path) {
        let token = existing.trim();
        if is_valid_token(token) {
            return Ok(token.to_string());
        }
    }

    let token = generate_token();
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let mut file = options.open(&path)?;
    file.write_all(token.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    }

    Ok(token)
}

pub fn is_valid_token(token: &str) -> bool {
    token.len() == 64 && token.chars().all(|character| character.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_256_bit_hex_tokens() {
        let token = generate_token();
        assert!(is_valid_token(&token));
        assert_ne!(token, generate_token());
    }

    #[test]
    fn persists_and_reloads_the_same_token() {
        let directory = tempfile::tempdir().unwrap();
        let first = load_or_create_token(directory.path()).unwrap();
        let second = load_or_create_token(directory.path()).unwrap();

        assert_eq!(first, second);
        assert!(is_valid_token(&first));
    }

    #[test]
    fn replaces_a_malformed_token_file() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join(TOKEN_FILE), "not-a-token").unwrap();

        let token = load_or_create_token(directory.path()).unwrap();
        assert!(is_valid_token(&token));
        assert_eq!(
            fs::read_to_string(directory.path().join(TOKEN_FILE))
                .unwrap()
                .trim(),
            token
        );
    }

    #[cfg(unix)]
    #[test]
    fn token_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        load_or_create_token(directory.path()).unwrap();
        let mode = fs::metadata(directory.path().join(TOKEN_FILE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;

        assert_eq!(mode, 0o600);
    }
}
