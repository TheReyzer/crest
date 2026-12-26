//! Vault import and encrypted export formats (Windows):
//! - Encrypted Crest backups (PBKDF2-HMAC-SHA256 + AES-256-GCM) for both export and import.
//! - Unencrypted import from password CSVs (Chrome/Edge, Bitwarden, 1Password, Apple Passwords, Firefox),
//!   otpauth:// URI lists, and unencrypted Bitwarden/Aegis JSON, with strict validation and reporting of
//!   entries that could not be imported.
//! Pure parsing, serialization, crypto, and deduplicating merge; file I/O and vault locking stay in `vault.rs`.

use std::collections::HashSet;

use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::vault::{normalize_secret, parse_input, parse_otpauth, Item, Kind, Otp};

pub(crate) const MAX_IMPORT_BYTES: u64 = 10 * 1024 * 1024;
pub(crate) const MAX_VAULT_ENTRIES: usize = 2_000;
pub(crate) const MIN_PASSPHRASE_LEN: usize = 12;
const PBKDF2_ITERATIONS: u32 = 600_000;
const MIN_ITERATIONS: u32 = 10_000;
const MAX_ITERATIONS: u32 = 2_000_000;
const ENCRYPTED_VERSION: u32 = 1;
const KDF_NAME: &str = "pbkdf2-sha256";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct PortItem {
    pub kind: Kind,
    pub name: String,
    #[serde(default)]
    pub username: String,
    pub secret: String,
    #[serde(default)]
    pub otp: Otp,
}

impl From<&Item> for PortItem {
    fn from(item: &Item) -> Self {
        Self {
            kind: item.kind,
            name: item.name.clone(),
            username: item.username.clone(),
            secret: item.secret.clone(),
            otp: item.otp.clone(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct BackupPayload {
    version: u32,
    items: Vec<PortItem>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EncryptedEnvelope {
    crest_vault: u32,
    kdf: String,
    iterations: u32,
    salt: String,
    nonce: String,
    ciphertext: String,
}

#[derive(Debug, PartialEq)]
pub(crate) struct ParsedImport {
    pub entries: Vec<PortItem>,
    pub not_imported: usize,
    pub plaintext: bool,
}

#[derive(Debug, PartialEq)]
pub(crate) enum ParseOutcome {
    NeedsPassphrase,
    Parsed(ParsedImport),
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct MergeSummary {
    pub added_passwords: usize,
    pub added_totp: usize,
    pub skipped: usize,
}

// ---------- PBKDF2-HMAC-SHA256 + AES-256-GCM ----------

/// RFC 2898 PBKDF2-HMAC-SHA256 deriving a single 32-byte (256-bit) key block.
pub(crate) fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut first = Vec::with_capacity(salt.len() + 4);
    first.extend_from_slice(salt);
    first.extend_from_slice(&1u32.to_be_bytes());
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(password).expect("HMAC takes any key length");
    mac.update(&first);
    let mut u: [u8; 32] = mac.finalize().into_bytes().into();
    let mut out = u;
    for _ in 1..iterations {
        let mut step = <Hmac<Sha256> as Mac>::new_from_slice(password).expect("HMAC takes any key length");
        step.update(&u);
        u = step.finalize().into_bytes().into();
        for (o, b) in out.iter_mut().zip(u.iter()) {
            *o ^= *b;
        }
    }
    out
}

pub(crate) fn encrypt_backup(items: &[Item], passphrase: &str) -> Result<String, String> {
    encrypt_backup_with_iterations(items, passphrase, PBKDF2_ITERATIONS)
}

fn encrypt_backup_with_iterations(items: &[Item], passphrase: &str, iterations: u32) -> Result<String, String> {
    if passphrase.chars().count() < MIN_PASSPHRASE_LEN {
        return Err("passphrase-short".into());
    }
    let payload = BackupPayload { version: ENCRYPTED_VERSION, items: items.iter().map(PortItem::from).collect() };
    let plain = serde_json::to_vec(&payload).map_err(|_| "write".to_string())?;
    let salt_key = Aes256Gcm::generate_key(&mut OsRng);
    let salt = &salt_key[..16];
    let key = pbkdf2_sha256(passphrase.as_bytes(), salt, iterations);
    let cipher = Aes256Gcm::new((&key).into());
    let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
    let ciphertext = cipher.encrypt(&nonce, plain.as_slice()).map_err(|_| "write".to_string())?;
    let b64 = base64::engine::general_purpose::STANDARD;
    let envelope = EncryptedEnvelope {
        crest_vault: ENCRYPTED_VERSION,
        kdf: KDF_NAME.into(),
        iterations,
        salt: b64.encode(salt),
        nonce: b64.encode(nonce.as_slice()),
        ciphertext: b64.encode(ciphertext),
    };
    serde_json::to_string_pretty(&envelope).map_err(|_| "write".to_string())
}

pub(crate) fn is_encrypted_backup(text: &str) -> bool {
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if !trimmed.starts_with('{') {
        return false;
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else { return false };
    val.get("crestVault").and_then(|v| v.as_u64()).is_some() && val.get("ciphertext").and_then(|v| v.as_str()).is_some()
}

pub(crate) fn decrypt_backup(text: &str, passphrase: &str) -> Result<ParsedImport, String> {
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    let env: EncryptedEnvelope = serde_json::from_str(trimmed).map_err(|_| "import-format".to_string())?;
    if env.crest_vault != ENCRYPTED_VERSION || env.kdf != KDF_NAME || !(MIN_ITERATIONS..=MAX_ITERATIONS).contains(&env.iterations) {
        return Err("import-format".into());
    }
    let b64 = base64::engine::general_purpose::STANDARD;
    let salt = b64.decode(&env.salt).map_err(|_| "import-format".to_string())?;
    let nonce_bytes = b64.decode(&env.nonce).map_err(|_| "import-format".to_string())?;
    let ciphertext = b64.decode(&env.ciphertext).map_err(|_| "import-format".to_string())?;
    if salt.len() < 8 || nonce_bytes.len() != 12 {
        return Err("import-format".into());
    }
    let key = pbkdf2_sha256(passphrase.as_bytes(), &salt, env.iterations);
    let plain = Aes256Gcm::new((&key).into())
        .decrypt(Nonce::from_slice(&nonce_bytes), ciphertext.as_slice())
        .map_err(|_| "wrong-passphrase".to_string())?;
    let payload: BackupPayload = serde_json::from_slice(&plain).map_err(|_| "import-format".to_string())?;
    if payload.items.len() > MAX_VAULT_ENTRIES {
        return Err("import-too-many".into());
    }
    let (entries, dropped) = sanitize_items(payload.items);
    if entries.is_empty() {
        return Err("import-empty".into());
    }
    Ok(ParsedImport { entries, not_imported: dropped, plaintext: false })
}

// ---------- Smart Auto-Detecting Import ----------

pub(crate) fn parse_import(text: &str, passphrase: Option<&str>) -> Result<ParseOutcome, String> {
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Err("import-empty".into());
    }
    if trimmed.starts_with('{') {
        if is_encrypted_backup(trimmed) {
            return match passphrase.filter(|p| !p.is_empty()) {
                Some(pass) => Ok(ParseOutcome::Parsed(decrypt_backup(trimmed, pass)?)),
                None => Ok(ParseOutcome::NeedsPassphrase),
            };
        }
        let parsed = parse_json_import(trimmed)?;
        if parsed.entries.is_empty() {
            return Err("import-empty".into());
        }
        return Ok(ParseOutcome::Parsed(parsed));
    }
    if trimmed.lines().any(|l| l.trim().to_ascii_lowercase().starts_with("otpauth://")) {
        let parsed = parse_otpauth_lines(trimmed)?;
        if parsed.entries.is_empty() {
            return Err("import-empty".into());
        }
        return Ok(ParseOutcome::Parsed(parsed));
    }
    let parsed = parse_csv_import(trimmed)?;
    if parsed.entries.is_empty() {
        return Err("import-empty".into());
    }
    Ok(ParseOutcome::Parsed(parsed))
}

fn parse_otpauth_lines(text: &str) -> Result<ParsedImport, String> {
    let mut out = Vec::new();
    let mut not_imported = 0usize;
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if let Some((secret, otp, issuer, account)) = parse_otpauth(l) {
            let name = if !issuer.is_empty() {
                issuer
            } else if !account.is_empty() {
                account.clone()
            } else {
                "2FA".into()
            };
            out.push(PortItem { kind: Kind::Totp, name, username: account, secret, otp });
            if out.len() > MAX_VAULT_ENTRIES {
                return Err("import-too-many".into());
            }
        } else {
            not_imported += 1;
        }
    }
    let (entries, dropped) = sanitize_items(out);
    Ok(ParsedImport { entries, not_imported: not_imported + dropped, plaintext: true })
}

fn parse_json_import(text: &str) -> Result<ParsedImport, String> {
    let root: serde_json::Value = serde_json::from_str(text).map_err(|_| "import-format".to_string())?;

    // Refuse encrypted Bitwarden JSON (and password-protected Aegis JSON where `db` is a ciphertext string).
    if root.get("encrypted").and_then(|v| v.as_bool()) == Some(true)
        || root.get("passwordProtected").and_then(|v| v.as_bool()) == Some(true)
        || root.get("encKeyValidation_DO_NOT_EDIT").is_some()
        || root.get("db").and_then(|v| v.as_str()).is_some()
    {
        return Err("import-encrypted-unsupported".into());
    }

    let mut out = Vec::new();
    let mut not_imported = 0usize;

    // 1) Aegis unencrypted export: { "db": { "entries": [ { "type": "totp", ... } ] } }
    if let Some(entries) = root.get("db").and_then(|d| d.get("entries")).and_then(|e| e.as_array()) {
        for e in entries {
            if !e.get("type").and_then(|v| v.as_str()).is_some_and(|t| t.eq_ignore_ascii_case("totp")) {
                not_imported += 1;
                continue;
            }
            let Some(info) = e.get("info") else {
                not_imported += 1;
                continue;
            };
            let Some(raw_secret) = info.get("secret").and_then(|v| v.as_str()) else {
                not_imported += 1;
                continue;
            };
            let Some(secret) = normalize_secret(raw_secret) else {
                not_imported += 1;
                continue;
            };
            let algo = info.get("algo").and_then(|v| v.as_str()).unwrap_or("SHA1");
            let digits = info.get("digits").and_then(|v| v.as_u64()).unwrap_or(6);
            let period = info.get("period").and_then(|v| v.as_u64()).unwrap_or(30);
            let Some(otp) = validate_otp(algo, digits, period) else {
                not_imported += 1;
                continue;
            };
            let issuer = e.get("issuer").and_then(|v| v.as_str()).unwrap_or("").trim();
            let account = e.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
            let name = if !issuer.is_empty() { issuer } else if !account.is_empty() { account } else { "2FA" };
            out.push(PortItem { kind: Kind::Totp, name: name.into(), username: account.into(), secret, otp });
            if out.len() > MAX_VAULT_ENTRIES {
                return Err("import-too-many".into());
            }
        }
        let (clean, dropped) = sanitize_items(out);
        return Ok(ParsedImport { entries: clean, not_imported: not_imported + dropped, plaintext: true });
    }

    // 2) Bitwarden unencrypted JSON or plain Crest JSON: { "items": [...] }
    if let Some(items) = root.get("items").and_then(|v| v.as_array()) {
        for item in items {
            // Plain Crest format (only when `kind` is explicitly present so Bitwarden items never match).
            if item.get("kind").is_some() {
                if let Ok(parsed) = serde_json::from_value::<PortItem>(item.clone()) {
                    out.push(parsed);
                    if out.len() > MAX_VAULT_ENTRIES {
                        return Err("import-too-many".into());
                    }
                } else {
                    not_imported += 1;
                }
                continue;
            }
            // Bitwarden non-login items (secure notes, cards, identities, SSH keys) are not supported.
            if item.get("type").and_then(|v| v.as_u64()) != Some(1) {
                not_imported += 1;
                continue;
            }
            let Some(login) = item.get("login") else {
                not_imported += 1;
                continue;
            };
            let raw_name = item.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
            let uri = login
                .get("uris")
                .and_then(|u| u.as_array())
                .and_then(|a| a.first())
                .and_then(|u| u.get("uri"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let name = if !raw_name.is_empty() { raw_name.to_string() } else { host_of(uri) };
            let username = login.get("username").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let pw = login.get("password").and_then(|v| v.as_str()).filter(|p| !p.is_empty());
            let totp_raw = login.get("totp").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());

            let mut added_any = false;
            if let Some(password) = pw {
                if !name.is_empty() {
                    out.push(PortItem { kind: Kind::Password, name: name.clone(), username: username.clone(), secret: password.to_string(), otp: Otp::default() });
                    added_any = true;
                } else {
                    not_imported += 1;
                }
            }
            if let Some(totp_text) = totp_raw {
                if let Ok((secret, otp, acc)) = parse_input(totp_text) {
                    let totp_name = if !name.is_empty() { name } else if !acc.is_empty() { acc.clone() } else { "2FA".into() };
                    let totp_user = if !username.is_empty() { username } else { acc };
                    out.push(PortItem { kind: Kind::Totp, name: totp_name, username: totp_user, secret, otp });
                    added_any = true;
                } else {
                    not_imported += 1;
                }
            }
            if !added_any && pw.is_none() && totp_raw.is_none() {
                not_imported += 1;
            }
            if out.len() > MAX_VAULT_ENTRIES {
                return Err("import-too-many".into());
            }
        }
        let (clean, dropped) = sanitize_items(out);
        return Ok(ParsedImport { entries: clean, not_imported: not_imported + dropped, plaintext: true });
    }

    Err("import-format".into())
}

/// RFC 4180 CSV parser supporting quoted fields, escaped quotes, and embedded line breaks.
fn parse_csv_rows(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
        } else {
            match c {
                '"' if field.is_empty() => in_quotes = true,
                ',' => {
                    row.push(std::mem::take(&mut field));
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    row.push(std::mem::take(&mut field));
                    if row.iter().any(|s| !s.trim().is_empty()) {
                        rows.push(std::mem::take(&mut row));
                    } else {
                        row.clear();
                    }
                }
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    if row.iter().any(|s| !s.trim().is_empty()) {
                        rows.push(std::mem::take(&mut row));
                    } else {
                        row.clear();
                    }
                }
                _ => field.push(c),
            }
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        if row.iter().any(|s| !s.trim().is_empty()) {
            rows.push(row);
        }
    }
    rows
}

fn parse_csv_import(text: &str) -> Result<ParsedImport, String> {
    let rows = parse_csv_rows(text);
    if rows.len() < 2 {
        return Err("import-format".into());
    }
    let headers: Vec<String> = rows[0].iter().map(|h| h.trim().to_ascii_lowercase()).collect();
    let find = |names: &[&str]| headers.iter().position(|h| names.contains(&h.as_str()));
    let col_name = find(&["name", "title", "service", "site", "login_name"]);
    let col_url = find(&["url", "origin_url", "login_uri", "website", "hostname"]);
    let col_user = find(&["username", "login_username", "user", "email", "login"]);
    let col_pass = find(&["password", "login_password", "pass"]);
    let col_totp = find(&["totp", "login_totp", "otpauth", "otp", "2fa"]);
    if col_pass.is_none() && col_totp.is_none() {
        return Err("import-format".into());
    }
    fn cell(row: &[String], idx: Option<usize>) -> &str {
        idx.and_then(|i| row.get(i)).map(|s| s.as_str()).unwrap_or("")
    }
    let mut out = Vec::new();
    let mut not_imported = 0usize;
    for row in &rows[1..] {
        let raw_name = cell(row, col_name).trim();
        let url = cell(row, col_url).trim();
        let name = if !raw_name.is_empty() { raw_name.to_string() } else { host_of(url) };
        let username = cell(row, col_user).trim().to_string();
        let password = cell(row, col_pass);
        let totp_raw = cell(row, col_totp).trim();
        let mut added_any = false;
        if !password.is_empty() {
            if !name.is_empty() {
                out.push(PortItem { kind: Kind::Password, name: name.clone(), username: username.clone(), secret: password.to_string(), otp: Otp::default() });
                added_any = true;
            } else {
                not_imported += 1;
            }
        }
        if !totp_raw.is_empty() {
            if let Ok((secret, otp, acc)) = parse_input(totp_raw) {
                let totp_name = if !name.is_empty() { name } else if !acc.is_empty() { acc.clone() } else { "2FA".into() };
                let totp_user = if !username.is_empty() { username } else { acc };
                out.push(PortItem { kind: Kind::Totp, name: totp_name, username: totp_user, secret, otp });
                added_any = true;
            } else {
                not_imported += 1;
            }
        }
        if !added_any && password.is_empty() && totp_raw.is_empty() {
            not_imported += 1;
        }
        if out.len() > MAX_VAULT_ENTRIES {
            return Err("import-too-many".into());
        }
    }
    let (clean, dropped) = sanitize_items(out);
    Ok(ParsedImport { entries: clean, not_imported: not_imported + dropped, plaintext: true })
}

fn host_of(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let without_scheme = trimmed.split_once("://").map(|(_, rest)| rest).unwrap_or(trimmed);
    let host = without_scheme.split(['/', '?', '#']).next().unwrap_or("").trim();
    host.strip_prefix("www.").unwrap_or(host).to_string()
}

/// Strictly validates TOTP parameters so unsupported algorithms or digit counts are rejected rather than producing wrong codes.
fn validate_otp(raw_algo: &str, digits: u64, period: u64) -> Option<Otp> {
    let algorithm = match raw_algo.trim().to_ascii_uppercase().as_str() {
        "" | "SHA1" => "SHA1".into(),
        "SHA256" => "SHA256".into(),
        "SHA512" => "SHA512".into(),
        _ => return None,
    };
    if !(6..=8).contains(&digits) || !(1..=300).contains(&period) {
        return None;
    }
    Some(Otp { algorithm, digits: digits as u32, period })
}

fn sanitize_items(items: Vec<PortItem>) -> (Vec<PortItem>, usize) {
    let mut out = Vec::new();
    let mut dropped = 0usize;
    for mut item in items {
        item.name = item.name.trim().to_string();
        item.username = item.username.trim().to_string();
        if item.name.is_empty() || item.secret.is_empty() {
            dropped += 1;
            continue;
        }
        match item.kind {
            Kind::Password => {
                item.otp = Otp::default();
                out.push(item);
            }
            Kind::Totp => {
                let Some(secret) = normalize_secret(&item.secret) else {
                    dropped += 1;
                    continue;
                };
                let Some(otp) = validate_otp(&item.otp.algorithm, item.otp.digits as u64, item.otp.period) else {
                    dropped += 1;
                    continue;
                };
                item.secret = secret;
                item.otp = otp;
                out.push(item);
            }
        }
    }
    (out, dropped)
}

/// Merges imported items into `existing`, ignoring exact duplicates, capping total vault entries at MAX_VAULT_ENTRIES,
/// and assigning collision-free IDs. Leaves `existing` untouched if the limit would be exceeded.
pub(crate) fn merge_items(existing: &mut Vec<Item>, incoming: Vec<PortItem>, base_nanos: u128, now: u64) -> Result<MergeSummary, String> {
    let mut pw_seen: HashSet<(String, String, String)> = existing
        .iter()
        .filter(|i| i.kind == Kind::Password)
        .map(|i| (i.name.to_lowercase(), i.username.to_lowercase(), i.secret.clone()))
        .collect();
    let mut totp_seen: HashSet<String> = existing.iter().filter(|i| i.kind == Kind::Totp).map(|i| i.secret.clone()).collect();
    let mut to_add = Vec::new();
    let mut summary = MergeSummary::default();
    for (seq, item) in incoming.into_iter().enumerate() {
        match item.kind {
            Kind::Password => {
                let key = (item.name.to_lowercase(), item.username.to_lowercase(), item.secret.clone());
                if !pw_seen.insert(key) {
                    summary.skipped += 1;
                    continue;
                }
                to_add.push(Item {
                    id: format!("{base_nanos:x}-{seq}"),
                    kind: Kind::Password,
                    name: item.name,
                    username: item.username,
                    secret: item.secret,
                    otp: Otp::default(),
                    created: now,
                });
                summary.added_passwords += 1;
            }
            Kind::Totp => {
                if !totp_seen.insert(item.secret.clone()) {
                    summary.skipped += 1;
                    continue;
                }
                to_add.push(Item {
                    id: format!("{base_nanos:x}-{seq}"),
                    kind: Kind::Totp,
                    name: item.name,
                    username: item.username,
                    secret: item.secret,
                    otp: item.otp,
                    created: now,
                });
                summary.added_totp += 1;
            }
        }
    }
    if existing.len() + to_add.len() > MAX_VAULT_ENTRIES {
        return Err("import-too-many".into());
    }
    existing.extend(to_add);
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pw(id: &str, name: &str, user: &str, secret: &str) -> Item {
        Item { id: id.into(), kind: Kind::Password, name: name.into(), username: user.into(), secret: secret.into(), otp: Otp::default(), created: 1 }
    }

    fn totp_item(id: &str, name: &str, user: &str, secret: &str) -> Item {
        Item {
            id: id.into(),
            kind: Kind::Totp,
            name: name.into(),
            username: user.into(),
            secret: secret.into(),
            otp: Otp { algorithm: "SHA256".into(), digits: 6, period: 30 },
            created: 1,
        }
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn pbkdf2_sha256_matches_standard_vectors() {
        assert_eq!(
            hex(&pbkdf2_sha256(b"password", b"salt", 1)),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        assert_eq!(
            hex(&pbkdf2_sha256(b"password", b"salt", 2)),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
        assert_eq!(
            hex(&pbkdf2_sha256(b"password", b"salt", 4096)),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
        );
    }

    #[test]
    fn encrypted_backup_enforces_12_char_passphrase_and_round_trips() {
        let items = vec![
            pw("1", "GitHub", "alice@example.com", "p@ss,with\"quotes"),
            totp_item("2", "GitHub", "alice@example.com", "JBSWY3DPEHPK3PXP"),
        ];
        assert_eq!(encrypt_backup_with_iterations(&items, "11-char-key", 10_000).unwrap_err(), "passphrase-short");
        let enc = encrypt_backup_with_iterations(&items, "12-char-pass", 10_000).unwrap();
        assert!(is_encrypted_backup(&enc));
        assert_eq!(parse_import(&enc, None).unwrap(), ParseOutcome::NeedsPassphrase);
        assert_eq!(decrypt_backup(&enc, "wrong-passphrase").unwrap_err(), "wrong-passphrase");
        let ParseOutcome::Parsed(decoded) = parse_import(&enc, Some("12-char-pass")).unwrap() else {
            panic!("expected parsed backup");
        };
        assert!(!decoded.plaintext);
        assert_eq!(decoded.not_imported, 0);
        assert_eq!(decoded.entries.len(), 2);
        assert_eq!(decoded.entries[0].secret, "p@ss,with\"quotes");
        assert_eq!(decoded.entries[1].secret, "JBSWY3DPEHPK3PXP");
        assert_eq!(decoded.entries[1].otp.algorithm, "SHA256");
    }

    #[test]
    fn imports_otpauth_column_reports_unimported_items_and_rejects_unsupported_otp_params() {
        // 1Password / Apple Passwords CSV with OTPAuth column, nameless row, note row, and invalid TOTP
        let csv = "\u{feff}Title,URL,Username,Password,OTPAuth\r\n\
            Example,https://www.example.com,me@ex.com,s3cr3t,otpauth://totp/Example:me@ex.com?secret=JBSWY3DPEHPK3PXP\r\n\
            ,,no-name@ex.com,orphanpass,\r\n\
            SecureNote,,,,\r\n\
            BadOtp,https://bad.ex,u,pw2,otpauth://hotp/Bad?secret=JBSWY3DPEHPK3PXP\r\n";
        let ParseOutcome::Parsed(from_csv) = parse_import(csv, None).unwrap() else { panic!("expected csv") };
        assert!(from_csv.plaintext);
        assert_eq!(from_csv.entries.len(), 3); // Example pw + Example totp + BadOtp pw
        assert_eq!(from_csv.not_imported, 3); // nameless pw + empty note row + HOTP code

        // Aegis JSON with valid TOTP + HOTP + Steam + unsupported MD5/5-digit TOTP
        let aegis = r#"{"db":{"entries":[
            {"type":"totp","name":"user@a.com","issuer":"GitLab","info":{"secret":"JBSWY3DPEHPK3PXP","algo":"SHA1","digits":6,"period":30}},
            {"type":"hotp","name":"h","issuer":"H","info":{"secret":"JBSWY3DPEHPK3PXP","algo":"SHA1","digits":6,"period":30}},
            {"type":"steam","name":"s","issuer":"Steam","info":{"secret":"JBSWY3DPEHPK3PXP","algo":"SHA1","digits":5,"period":30}},
            {"type":"totp","name":"badalgo","issuer":"X","info":{"secret":"JBSWY3DPEHPK3PXP","algo":"MD5","digits":6,"period":30}},
            {"type":"totp","name":"baddigits","issuer":"Y","info":{"secret":"JBSWY3DPEHPK3PXP","algo":"SHA1","digits":5,"period":30}}
        ]}}"#;
        let ParseOutcome::Parsed(from_aegis) = parse_import(aegis, None).unwrap() else { panic!("expected aegis") };
        assert!(from_aegis.plaintext);
        assert_eq!(from_aegis.entries.len(), 1);
        assert_eq!(from_aegis.not_imported, 4);

        // Bitwarden JSON with login + note (type 2) + card (type 3)
        let bw = r#"{"items":[
            {"type":1,"name":"Cloudflare","login":{"username":"ops@ex.com","password":"pw1","totp":"otpauth://totp/Cloudflare:ops@ex.com?secret=JBSWY3DPEHPK3PXP"}},
            {"type":2,"name":"My Note","notes":"secret"},
            {"type":3,"name":"My Card"}
        ]}"#;
        let ParseOutcome::Parsed(from_bw) = parse_import(bw, None).unwrap() else { panic!("expected bitwarden") };
        assert!(from_bw.plaintext);
        assert_eq!(from_bw.entries.len(), 2);
        assert_eq!(from_bw.not_imported, 2);

        // Encrypted Bitwarden JSON and encrypted Aegis JSON are explicitly refused
        assert_eq!(
            parse_import(r#"{"encrypted":true,"items":[{"type":1,"name":"2.abc|def"}]}"#, None).unwrap_err(),
            "import-encrypted-unsupported"
        );
        assert_eq!(
            parse_import(r#"{"version":1,"header":{},"db":"base64ciphertext"}"#, None).unwrap_err(),
            "import-encrypted-unsupported"
        );
    }

    #[test]
    fn merge_deduplicates_generates_unique_ids_and_enforces_entry_limit() {
        let mut existing = vec![
            pw("e1", "GitHub", "alice", "pw1"),
            totp_item("e2", "GitHub", "alice", "JBSWY3DPEHPK3PXP"),
        ];
        let incoming = vec![
            PortItem { kind: Kind::Password, name: "github".into(), username: "ALICE".into(), secret: "pw1".into(), otp: Otp::default() },
            PortItem { kind: Kind::Password, name: "GitLab".into(), username: "alice".into(), secret: "pw2".into(), otp: Otp::default() },
            PortItem { kind: Kind::Totp, name: "GitHub Copy".into(), username: "alice".into(), secret: "JBSWY3DPEHPK3PXP".into(), otp: Otp::default() },
            PortItem { kind: Kind::Totp, name: "GitLab".into(), username: "alice".into(), secret: "HXDMVJECJJWSRB3HWIZR4IFUGFTMXBOZ".into(), otp: Otp::default() },
        ];
        let summary = merge_items(&mut existing, incoming, 12345, 999).unwrap();
        assert_eq!(summary, MergeSummary { added_passwords: 1, added_totp: 1, skipped: 2 });
        assert_eq!(existing.len(), 4);
        assert_ne!(existing[2].id, existing[3].id);

        // Over-limit import fails without mutating `existing`.
        let too_many: Vec<PortItem> = (0..MAX_VAULT_ENTRIES)
            .map(|i| PortItem { kind: Kind::Password, name: format!("Site {i}"), username: "u".into(), secret: "p".into(), otp: Otp::default() })
            .collect();
        assert_eq!(merge_items(&mut existing, too_many, 99, 1000).unwrap_err(), "import-too-many");
        assert_eq!(existing.len(), 4);
    }
}
