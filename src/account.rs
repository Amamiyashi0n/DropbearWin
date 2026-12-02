use hmac::Hmac;
use pbkdf2::pbkdf2;
use rand::RngCore;
use russh::keys::{self, Algorithm, PrivateKey, PublicKey};
use sha2::Sha256;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Semaphore;

pub const DEFAULT_ITERATIONS: u32 = 100_000;
const MIN_ITERATIONS: u32 = 10_000;
const MAX_ITERATIONS: u32 = 2_000_000;

#[derive(Clone, Debug)]
pub struct AccountRecord {
    pub username: String,
    pub iterations: u32,
    pub salt: [u8; 32],
    pub digest: [u8; 32],
}

#[derive(Clone)]
pub struct AccountStore {
    pub data_dir: PathBuf,
    kdf_gate: Arc<Semaphore>,
}

impl AccountStore {
    pub fn new(explicit_dir: Option<PathBuf>) -> Result<Self, String> {
        let data_dir = resolve_data_dir(explicit_dir)?;
        fs::create_dir_all(&data_dir)
            .map_err(|e| format!("failed to create data dir {}: {}", data_dir.display(), e))?;
        let permits = kdf_concurrency_limit();
        Ok(Self {
            data_dir,
            kdf_gate: Arc::new(Semaphore::new(permits)),
        })
    }

    pub fn account_path(&self) -> PathBuf {
        let conf = self.data_dir.join("account.conf");
        if conf.is_file() {
            return conf;
        }
        let legacy = self.data_dir.join("account");
        if legacy.is_file() {
            return legacy;
        }
        conf
    }

    pub fn authorized_keys_path(&self) -> PathBuf {
        self.data_dir.join("authorized_keys")
    }

    pub fn hostkey_path(&self) -> PathBuf {
        self.data_dir.join("hostkey_ed25519_openssh")
    }

    pub fn load_account(&self) -> Result<AccountRecord, String> {
        let path = self.account_path();
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("failed to read account file {}: {}", path.display(), e))?;
        let mut lines = text.lines();
        let username = lines
            .next()
            .unwrap_or("")
            .trim_end_matches('\r')
            .to_string();
        let hash_line = lines.next().unwrap_or("").trim_end_matches('\r');
        if username.is_empty() {
            return Err("empty username in account file".to_string());
        }
        parse_pbkdf2_line(&username, hash_line)
    }

    pub fn write_account(&self, username: &str, password: &str) -> Result<(), String> {
        if username.is_empty() || username.contains('\n') || username.contains('\r') {
            return Err("invalid username".to_string());
        }
        let mut salt = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut salt);
        let mut digest = [0u8; 32];
        pbkdf2::<Hmac<Sha256>>(password.as_bytes(), &salt, DEFAULT_ITERATIONS, &mut digest)
            .map_err(|e| format!("pbkdf2 failed: {}", e))?;
        let content = format!(
            "{}\npbkdf2-sha256${}${}${}\n",
            username,
            DEFAULT_ITERATIONS,
            hex::encode(salt),
            hex::encode(digest)
        );
        let path = self.account_path();
        let tmp = self.data_dir.join("account.tmp");
        fs::write(&tmp, content.as_bytes())
            .map_err(|e| format!("failed to write {}: {}", tmp.display(), e))?;
        if fs::rename(&tmp, &path).is_err() {
            let _ = fs::remove_file(&path);
            fs::rename(&tmp, &path)
                .map_err(|e| format!("failed to replace {}: {}", path.display(), e))?;
        }
        Ok(())
    }

    pub async fn verify_password(&self, username: &str, password: &str) -> bool {
        let rec = match self.load_account() {
            Ok(r) => r,
            Err(_) => return false,
        };
        if !constant_time_eq(username.as_bytes(), rec.username.as_bytes()) {
            return false;
        }
        let permit = match tokio::time::timeout(
            std::time::Duration::from_secs(30),
            self.kdf_gate.acquire(),
        )
        .await
        {
            Ok(Ok(p)) => p,
            _ => return false,
        };
        let pwd = password.as_bytes().to_vec();
        let salt = rec.salt;
        let iters = rec.iterations;
        let expected = rec.digest;
        let ok = tokio::task::spawn_blocking(move || {
            let mut derived = [0u8; 32];
            if pbkdf2::<Hmac<Sha256>>(&pwd, &salt, iters, &mut derived).is_err() {
                return false;
            }
            constant_time_eq(&derived, &expected)
        })
        .await
        .unwrap_or(false);
        drop(permit);
        ok
    }

    pub fn verify_publickey(&self, username: &str, candidate: &PublicKey) -> bool {
        if let Ok(rec) = self.load_account() {
            if !constant_time_eq(username.as_bytes(), rec.username.as_bytes()) {
                return false;
            }
        }
        let path = self.authorized_keys_path();
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(_) => return false,
        };
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Ok(pk) = PublicKey::from_openssh(trimmed) {
                if pk.key_data() == candidate.key_data() {
                    return true;
                }
            }
        }
        false
    }

    pub fn has_account(&self) -> bool {
        self.load_account().is_ok()
    }

    /// Interactive first-run account & password setup (compatible with legacy C DropbearWin).
    /// Masks password input when stdin is an interactive Windows console; supports piped stdin for tests.
    pub fn prompt_first_run_setup(&self) -> Result<String, String> {
        let stdin = std::io::stdin();
        let mut reader = stdin.lock();
        let stdout = std::io::stdout();
        let mut writer = stdout.lock();
        self.prompt_first_run_setup_with_io(&mut reader, &mut writer, true)
    }

    pub fn prompt_first_run_setup_with_io<R: std::io::BufRead, W: std::io::Write>(
        &self,
        reader: &mut R,
        writer: &mut W,
        mask_console: bool,
    ) -> Result<String, String> {
        let _ = write!(writer, "Dropbear for Windows first-run setup\nSSH username: ");
        let _ = writer.flush();
        let username = read_trimmed_line(reader)?
            .ok_or_else(|| "setup cancelled: no username provided".to_string())?;
        if username.is_empty() || username.contains('\n') || username.contains('\r') {
            return Err("invalid or empty username".to_string());
        }

        loop {
            let _ = write!(writer, "SSH password: ");
            let _ = writer.flush();
            let password = read_secret_line(reader, writer, mask_console)?
                .ok_or_else(|| "setup cancelled: no password provided".to_string())?;
            if password.is_empty() {
                let _ = writeln!(writer, "Password cannot be empty. Please try again.");
                continue;
            }
            let _ = write!(writer, "Confirm SSH password: ");
            let _ = writer.flush();
            let confirm = read_secret_line(reader, writer, mask_console)?
                .ok_or_else(|| "setup cancelled: password confirmation aborted".to_string())?;
            if password == confirm {
                self.write_account(&username, &password)?;
                let _ = writeln!(writer, "Configuration created in {}", self.data_dir.display());
                return Ok(username);
            }
            let _ = writeln!(writer, "Passwords do not match. Please try again.");
        }
    }

    pub fn load_or_create_hostkey(&self) -> Result<PrivateKey, String> {
        let path = self.hostkey_path();
        if path.is_file() {
            return keys::load_secret_key(&path, None)
                .map_err(|e| format!("failed to load hostkey {}: {}", path.display(), e));
        }
        let key = PrivateKey::random(&mut rand::rngs::OsRng, Algorithm::Ed25519)
            .map_err(|e| format!("failed to generate ed25519 hostkey: {}", e))?;
        let pem = key
            .to_openssh(keys::ssh_key::LineEnding::LF)
            .map_err(|e| format!("failed to encode hostkey: {}", e))?;
        fs::write(&path, pem.as_bytes())
            .map_err(|e| format!("failed to write hostkey {}: {}", path.display(), e))?;
        Ok(key)
    }
}

fn parse_pbkdf2_line(username: &str, line: &str) -> Result<AccountRecord, String> {
    let parts: Vec<&str> = line.split('$').collect();
    if parts.len() != 4 || parts[0] != "pbkdf2-sha256" {
        return Err("invalid account hash format (expected pbkdf2-sha256$iters$salt$digest)".into());
    }
    let iterations: u32 = parts[1]
        .parse()
        .map_err(|_| "invalid pbkdf2 iteration count".to_string())?;
    if !(MIN_ITERATIONS..=MAX_ITERATIONS).contains(&iterations) {
        return Err(format!("pbkdf2 iterations out of bounds: {}", iterations));
    }
    let salt_vec = hex::decode(parts[2]).map_err(|_| "invalid salt hex".to_string())?;
    let digest_vec = hex::decode(parts[3]).map_err(|_| "invalid digest hex".to_string())?;
    if salt_vec.len() != 32 || digest_vec.len() != 32 {
        return Err("salt and digest must each be 32 bytes".to_string());
    }
    let mut salt = [0u8; 32];
    let mut digest = [0u8; 32];
    salt.copy_from_slice(&salt_vec);
    digest.copy_from_slice(&digest_vec);
    Ok(AccountRecord {
        username: username.to_string(),
        iterations,
        salt,
        digest,
    })
}

pub fn resolve_data_dir(explicit: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(d) = explicit {
        return Ok(d);
    }
    if let Ok(env_dir) = env::var("DROPBEAR_WIN_DATA_DIR") {
        if !env_dir.is_empty() {
            return Ok(PathBuf::from(env_dir));
        }
    }
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    if let Some(ref dir) = exe_dir {
        if dir.join("dropbear-win.installed").is_file() {
            if let Some(pd) = installed_data_path() {
                return Ok(pd);
            }
        }
        let portable = dir.join("dropbear-win-data");
        if portable.is_dir() || fs::create_dir_all(&portable).is_ok() {
            return Ok(portable);
        }
    }
    if let Some(pd) = installed_data_path() {
        return Ok(pd);
    }
    Ok(env::temp_dir().join("DropbearWin"))
}

pub fn installed_data_path() -> Option<PathBuf> {
    if let Ok(pd) = env::var("ProgramData") {
        if !pd.is_empty() {
            return Some(Path::new(&pd).join("DropbearWin"));
        }
    }
    if let Ok(au) = env::var("ALLUSERSPROFILE") {
        if !au.is_empty() {
            return Some(Path::new(&au).join("Application Data").join("DropbearWin"));
        }
    }
    None
}

fn kdf_concurrency_limit() -> usize {
    if let Ok(v) = env::var("DROPBEAR_WIN_KDF_CONCURRENCY") {
        if let Ok(n) = v.parse::<usize>() {
            if (1..=16).contains(&n) {
                return n;
            }
        }
    }
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    (cpus / 4).clamp(1, 3)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn read_trimmed_line<R: std::io::BufRead>(reader: &mut R) -> Result<Option<String>, String> {
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| format!("failed to read input: {}", e))?;
    if n == 0 {
        return Ok(None);
    }
    while line.ends_with('\n') || line.ends_with('\r') {
        line.pop();
    }
    Ok(Some(line))
}

fn read_secret_line<R: std::io::BufRead, W: std::io::Write>(
    reader: &mut R,
    writer: &mut W,
    mask_console: bool,
) -> Result<Option<String>, String> {
    #[cfg(windows)]
    {
        if mask_console {
            use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
            use windows_sys::Win32::System::Console::{
                GetConsoleMode, GetStdHandle, SetConsoleMode, ENABLE_ECHO_INPUT, STD_INPUT_HANDLE,
            };
            let h = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
            let mut prev_mode: u32 = 0;
            let is_con = !h.is_null()
                && h != INVALID_HANDLE_VALUE
                && unsafe { GetConsoleMode(h, &mut prev_mode) != 0 };
            if is_con {
                unsafe {
                    let _ = SetConsoleMode(h, prev_mode & !ENABLE_ECHO_INPUT);
                }
                let res = read_trimmed_line(reader);
                unsafe {
                    let _ = SetConsoleMode(h, prev_mode);
                }
                let _ = writeln!(writer);
                let _ = writer.flush();
                return res;
            }
        }
    }
    let _ = (writer, mask_console);
    read_trimmed_line(reader)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pbkdf2_roundtrip_and_parse() {
        let dir = env::temp_dir().join(format!("db-win-acc-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = AccountStore::new(Some(dir.clone())).unwrap();
        store.write_account("alice", "s3cr3t!").unwrap();
        let rec = store.load_account().unwrap();
        assert_eq!(rec.username, "alice");
        assert_eq!(rec.iterations, DEFAULT_ITERATIONS);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        assert!(rt.block_on(store.verify_password("alice", "s3cr3t!")));
        assert!(!rt.block_on(store.verify_password("alice", "wrong")));
        assert!(!rt.block_on(store.verify_password("bob", "s3cr3t!")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_constant_time_eq() {
        assert!(constant_time_eq(b"hello", b"hello"));
        assert!(!constant_time_eq(b"hello", b"hellx"));
        assert!(!constant_time_eq(b"hello", b"hell"));
    }

    #[test]
    fn test_interactive_first_run_setup_with_retry() {
        let dir = env::temp_dir().join(format!("db-win-setup-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = AccountStore::new(Some(dir.clone())).unwrap();
        assert!(!store.has_account());

        let input = b"admin\npass1\npass2\nsecret99\nsecret99\n";
        let mut cursor = std::io::Cursor::new(&input[..]);
        let mut out = Vec::new();
        let user = store
            .prompt_first_run_setup_with_io(&mut cursor, &mut out, false)
            .unwrap();
        assert_eq!(user, "admin");
        assert!(store.has_account());
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Passwords do not match"));
        assert!(text.contains("Configuration created in"));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        assert!(rt.block_on(store.verify_password("admin", "secret99")));
        let _ = fs::remove_dir_all(&dir);
    }
}
