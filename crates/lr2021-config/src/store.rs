use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortalSettings {
    pub admin_hash: String,
    pub agent_address: String,
    pub agent_token: String,
    #[serde(default = "default_rx_env")]
    pub rx_env: PathBuf,
    #[serde(default = "default_system_config")]
    pub system_config: PathBuf,
    #[serde(default = "default_rx_status")]
    pub rx_status: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSettings {
    pub token: String,
    #[serde(default = "default_tx_env")]
    pub tx_env: PathBuf,
    #[serde(default = "default_tx_status")]
    pub tx_status: PathBuf,
}

fn default_rx_env() -> PathBuf {
    "/etc/default/lr2021-video-rx".into()
}
fn default_tx_env() -> PathBuf {
    "/etc/default/lr2021-video-tx".into()
}
fn default_system_config() -> PathBuf {
    "/var/lib/lr2021/system-config.json".into()
}
fn default_rx_status() -> PathBuf {
    "/run/lr2021/video-rx.status.json".into()
}
fn default_tx_status() -> PathBuf {
    "/run/lr2021/video-tx.status.json".into()
}

impl PortalSettings {
    pub fn load(path: &Path) -> Result<Self> {
        serde_json::from_slice(&fs::read(path).with_context(|| format!("read {}", path.display()))?)
            .with_context(|| format!("parse {}", path.display()))
    }
}

impl AgentSettings {
    pub fn load(path: &Path) -> Result<Self> {
        serde_json::from_slice(&fs::read(path).with_context(|| format!("read {}", path.display()))?)
            .with_context(|| format!("parse {}", path.display()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransactionRequest {
    pub id: String,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct StagedTransaction {
    env: BTreeMap<String, String>,
    previous: Option<String>,
    committed: bool,
}

#[derive(Clone)]
pub struct TransactionStore {
    env_path: PathBuf,
    directory: PathBuf,
}

impl TransactionStore {
    pub fn new(env_path: PathBuf, role: &str) -> Self {
        Self {
            env_path,
            directory: PathBuf::from("/var/lib/lr2021/config-transactions").join(role),
        }
    }

    #[cfg(test)]
    pub fn with_directory(env_path: PathBuf, directory: PathBuf) -> Self {
        Self {
            env_path,
            directory,
        }
    }

    pub fn stage(&self, request: &TransactionRequest) -> Result<()> {
        validate_transaction_id(&request.id)?;
        validate_env(&request.env)?;
        fs::create_dir_all(&self.directory)?;
        let transaction = StagedTransaction {
            env: request.env.clone(),
            previous: fs::read_to_string(&self.env_path).ok(),
            committed: false,
        };
        atomic_write_json(&self.transaction_path(&request.id), &transaction)
    }

    pub fn commit(&self, id: &str) -> Result<()> {
        let mut transaction = self.read(id)?;
        atomic_write(&self.env_path, render_env(&transaction.env).as_bytes())?;
        transaction.committed = true;
        atomic_write_json(&self.transaction_path(id), &transaction)
    }

    pub fn rollback(&self, id: &str) -> Result<()> {
        let transaction = self.read(id)?;
        if transaction.committed {
            match transaction.previous {
                Some(previous) => atomic_write(&self.env_path, previous.as_bytes())?,
                None if self.env_path.exists() => fs::remove_file(&self.env_path)?,
                None => {}
            }
        }
        self.finalize(id)
    }

    pub fn finalize(&self, id: &str) -> Result<()> {
        validate_transaction_id(id)?;
        let path = self.transaction_path(id);
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn read(&self, id: &str) -> Result<StagedTransaction> {
        validate_transaction_id(id)?;
        serde_json::from_slice(&fs::read(self.transaction_path(id))?)
            .context("parse staged transaction")
    }

    fn transaction_path(&self, id: &str) -> PathBuf {
        self.directory.join(format!("{id}.json"))
    }
}

pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    atomic_write(path, &serde_json::to_vec_pretty(value)?)
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut file = fs::File::create(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&temporary, path)?;
    Ok(())
}

pub fn read_json_value(path: &Path) -> serde_json::Value {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(serde_json::Value::Null)
}

pub fn read_env(path: &Path) -> BTreeMap<String, String> {
    let Ok(contents) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    contents
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (key, value) = line.split_once('=')?;
            Some((
                key.trim().to_string(),
                value.trim().trim_matches('"').to_string(),
            ))
        })
        .collect()
}

pub fn service_active(service: &str) -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", service])
        .status()
        .is_ok_and(|status| status.success())
}

pub fn restart_service(service: &str) -> Result<()> {
    let status = Command::new("systemctl")
        .args(["restart", service])
        .status()?;
    if !status.success() {
        bail!("systemctl restart {service} failed");
    }
    Ok(())
}

pub fn wait_for_state(path: &Path, accepted: &[&str], timeout: Duration) -> Result<()> {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if let Some(state) = read_json_value(path)
            .get("state")
            .and_then(|value| value.as_str())
        {
            if accepted.contains(&state) {
                return Ok(());
            }
        }
        thread::sleep(Duration::from_millis(200));
    }
    bail!(
        "service did not reach state {} within {timeout:?}",
        accepted.join("/")
    )
}

pub fn agent_request<T: Serialize>(
    address: &str,
    token: &str,
    path: &str,
    value: &T,
) -> Result<serde_json::Value> {
    let address: SocketAddr = address.parse().context("parse agent address")?;
    let body = serde_json::to_vec(value)?;
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    stream.set_read_timeout(Some(Duration::from_secs(12)))?;
    write!(stream,
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response)?;
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .context("invalid agent HTTP response")?;
    let headers = String::from_utf8_lossy(&response[..split]);
    let status = headers
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .context("invalid agent HTTP status")?;
    let body = &response[split + 4..];
    let parsed = serde_json::from_slice(body)
        .unwrap_or_else(|_| serde_json::json!({"error": String::from_utf8_lossy(body)}));
    if !(200..300).contains(&status) {
        bail!("agent returned HTTP {status}: {parsed}");
    }
    Ok(parsed)
}

fn validate_transaction_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        bail!("invalid transaction ID");
    }
    Ok(())
}

fn validate_env(env: &BTreeMap<String, String>) -> Result<()> {
    for (key, value) in env {
        if key.is_empty()
            || key.len() > 64
            || !key
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            bail!("invalid environment key");
        }
        if value.len() > 256 || value.contains(['\n', '\r', '\0']) {
            bail!("invalid environment value for {key}");
        }
        if !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_-.:".contains(&b))
        {
            bail!("unsafe environment value for {key}");
        }
    }
    Ok(())
}

fn render_env(env: &BTreeMap<String, String>) -> String {
    let mut output = String::from("# Managed by lr2021-config. Local edits are replaced.\n");
    for (key, value) in env {
        output.push_str(key);
        output.push('=');
        output.push_str(value);
        output.push('\n');
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transaction_commit_and_rollback_restore_exact_content() {
        let root = std::env::temp_dir().join(format!("lr2021-store-test-{}", std::process::id()));
        let env_path = root.join("video.env");
        let transaction_dir = root.join("transactions");
        fs::create_dir_all(&root).unwrap();
        fs::write(&env_path, "ORIGINAL=1\n").unwrap();
        let store = TransactionStore::with_directory(env_path.clone(), transaction_dir);
        let request = TransactionRequest {
            id: "test-1".into(),
            env: BTreeMap::from([("STREAM_ID".into(), "3001".into())]),
        };
        store.stage(&request).unwrap();
        store.commit(&request.id).unwrap();
        assert!(fs::read_to_string(&env_path)
            .unwrap()
            .contains("STREAM_ID=3001"));
        store.rollback(&request.id).unwrap();
        assert_eq!(fs::read_to_string(&env_path).unwrap(), "ORIGINAL=1\n");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn environment_store_rejects_injection() {
        let env = BTreeMap::from([("STREAM_ID".into(), "3001\nREBOOT=1".into())]);
        assert!(validate_env(&env).is_err());
    }
}
