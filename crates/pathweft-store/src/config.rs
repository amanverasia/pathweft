//! Configuration for `pathweft-store`: defaults, a small `key = value` file, and environment variables.
//! Precedence: defaults, then config file, then environment.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

/// Largest sealed object accepted (212 KiB).
pub const OBJECT_MAX_BYTES: u64 = 217_088;

#[derive(Clone, Debug)]
pub struct Config {
    pub listen: SocketAddr,
    pub data_dir: PathBuf,
    pub total_bytes: u64,
    pub bytes_per_hour: u64,
    pub per_address_bytes_per_hour: u64,
    pub max_connections: usize,
    pub max_connections_per_address: usize,
    pub address_header: String,
    pub min_free_bytes: u64,
    pub header_time: Duration,
    pub body_time: Duration,
    pub idle_time: Duration,
    pub min_speed_bytes_per_sec: u64,
    pub header_bytes: usize,
    pub sweep_interval: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:8097"
                .parse()
                .expect("valid default listen address"),
            data_dir: PathBuf::from("/var/lib/pathweft-store"),
            total_bytes: 10_000_000_000,
            bytes_per_hour: 1_000_000_000,
            per_address_bytes_per_hour: 50_000_000,
            max_connections: 256,
            max_connections_per_address: 32,
            address_header: "cf-connecting-ip".to_string(),
            min_free_bytes: 5_000_000_000,
            header_time: Duration::from_secs(10),
            body_time: Duration::from_secs(60),
            idle_time: Duration::from_secs(10),
            min_speed_bytes_per_sec: 1024,
            header_bytes: 16_384,
            sweep_interval: Duration::from_secs(300),
        }
    }
}

impl Config {
    /// Load defaults, optional config file, then environment variables.
    pub fn load(path: Option<&std::path::Path>) -> Result<Self, String> {
        let mut config = Self::default();
        if let Some(path) = path {
            let text = std::fs::read_to_string(path)
                .map_err(|_| format!("cannot read config file {}", path.display()))?;
            config.apply_file(&text)?;
        }
        config.apply_env()?;
        config.validate()?;
        Ok(config)
    }

    pub fn apply_file(&mut self, text: &str) -> Result<(), String> {
        for (index, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(format!("config line {}: expected key = value", index + 1));
            };
            let key = key.trim().to_ascii_lowercase();
            let value = strip_quotes(value.trim());
            if value.is_empty() {
                return Err(format!("config line {}: empty value for {key}", index + 1));
            }
            self.set(&key, value)
                .map_err(|e| format!("config line {}: {e}", index + 1))?;
        }
        Ok(())
    }

    fn apply_env(&mut self) -> Result<(), String> {
        let pairs = [
            ("PATHWEFT_STORE_LISTEN", "listen"),
            ("PATHWEFT_STORE_DATA", "data"),
            ("PATHWEFT_STORE_TOTAL_BYTES", "total_bytes"),
            ("PATHWEFT_STORE_BYTES_PER_HOUR", "bytes_per_hour"),
            (
                "PATHWEFT_STORE_PER_ADDRESS_BYTES_PER_HOUR",
                "per_address_bytes_per_hour",
            ),
            ("PATHWEFT_STORE_MAX_CONNECTIONS", "max_connections"),
            (
                "PATHWEFT_STORE_MAX_CONNECTIONS_PER_ADDRESS",
                "max_connections_per_address",
            ),
            ("PATHWEFT_STORE_ADDRESS_HEADER", "address_header"),
            ("PATHWEFT_STORE_MIN_FREE_BYTES", "min_free_bytes"),
            ("PATHWEFT_STORE_HEADER_TIME_SECS", "header_time_secs"),
            ("PATHWEFT_STORE_BODY_TIME_SECS", "body_time_secs"),
            ("PATHWEFT_STORE_IDLE_TIME_SECS", "idle_time_secs"),
            (
                "PATHWEFT_STORE_MIN_SPEED_BYTES_PER_SEC",
                "min_speed_bytes_per_sec",
            ),
            ("PATHWEFT_STORE_HEADER_BYTES", "header_bytes"),
            ("PATHWEFT_STORE_SWEEP_SECS", "sweep_secs"),
        ];
        for (env, key) in pairs {
            if let Ok(value) = std::env::var(env) {
                let value = value.trim();
                if !value.is_empty() {
                    self.set(key, value)
                        .map_err(|e| format!("environment {env}: {e}"))?;
                }
            }
        }
        Ok(())
    }

    fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        match key {
            "listen" => self.listen = parse_listen(value)?,
            "data" => self.data_dir = PathBuf::from(value),
            "total_bytes" => self.total_bytes = parse_size(value)?,
            "bytes_per_hour" => self.bytes_per_hour = parse_size(value)?,
            "per_address_bytes_per_hour" => self.per_address_bytes_per_hour = parse_size(value)?,
            "max_connections" => self.max_connections = parse_usize(value, "max_connections")?,
            "max_connections_per_address" => {
                self.max_connections_per_address =
                    parse_usize(value, "max_connections_per_address")?
            }
            "address_header" => {
                let name = value.to_ascii_lowercase();
                hyper::header::HeaderName::from_bytes(name.as_bytes())
                    .map_err(|_| "address_header is not a valid header name".to_string())?;
                self.address_header = name;
            }
            "min_free_bytes" => self.min_free_bytes = parse_size(value)?,
            "header_time_secs" => self.header_time = Duration::from_secs(parse_secs(value)?),
            "body_time_secs" => self.body_time = Duration::from_secs(parse_secs(value)?),
            "idle_time_secs" => self.idle_time = Duration::from_secs(parse_secs(value)?),
            "min_speed_bytes_per_sec" => self.min_speed_bytes_per_sec = parse_size(value)?,
            "header_bytes" => self.header_bytes = parse_usize(value, "header_bytes")?,
            "sweep_secs" => self.sweep_interval = Duration::from_secs(parse_secs(value)?),
            _ => return Err(format!("unknown setting {key}")),
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.data_dir.as_os_str().is_empty() {
            return Err("data folder is empty".to_string());
        }
        if self.total_bytes == 0 {
            return Err("total_bytes must be greater than zero".to_string());
        }
        if self.max_connections == 0 {
            return Err("max_connections must be greater than zero".to_string());
        }
        if self.max_connections_per_address == 0 {
            return Err("max_connections_per_address must be greater than zero".to_string());
        }
        if self.header_bytes < 8192 {
            return Err("header_bytes must be at least 8192".to_string());
        }
        if self.header_bytes > 65_536 {
            return Err("header_bytes must be at most 65536".to_string());
        }
        if self.min_speed_bytes_per_sec == 0 {
            return Err("min_speed_bytes_per_sec must be greater than zero".to_string());
        }
        for (name, value) in [
            ("header_time_secs", self.header_time),
            ("body_time_secs", self.body_time),
            ("idle_time_secs", self.idle_time),
            ("sweep_secs", self.sweep_interval),
        ] {
            if value.is_zero() {
                return Err(format!("{name} must be greater than zero"));
            }
        }
        let name = self.address_header.to_ascii_lowercase();
        hyper::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| "address_header is not a valid header name".to_string())?;
        Ok(())
    }

    pub fn summary(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("listen={}\n", self.listen));
        out.push_str(&format!("data={}\n", self.data_dir.display()));
        out.push_str(&format!("total_bytes={}\n", self.total_bytes));
        out.push_str(&format!("bytes_per_hour={}\n", self.bytes_per_hour));
        out.push_str(&format!(
            "per_address_bytes_per_hour={}\n",
            self.per_address_bytes_per_hour
        ));
        out.push_str(&format!("max_connections={}\n", self.max_connections));
        out.push_str(&format!(
            "max_connections_per_address={}\n",
            self.max_connections_per_address
        ));
        out.push_str(&format!("address_header={}\n", self.address_header));
        out.push_str(&format!("min_free_bytes={}\n", self.min_free_bytes));
        out.push_str(&format!(
            "header_time_secs={}\n",
            self.header_time.as_secs()
        ));
        out.push_str(&format!("body_time_secs={}\n", self.body_time.as_secs()));
        out.push_str(&format!("idle_time_secs={}\n", self.idle_time.as_secs()));
        out.push_str(&format!(
            "min_speed_bytes_per_sec={}\n",
            self.min_speed_bytes_per_sec
        ));
        out.push_str(&format!("header_bytes={}\n", self.header_bytes));
        out.push_str(&format!("sweep_secs={}\n", self.sweep_interval.as_secs()));
        out
    }
}

fn strip_quotes(value: &str) -> &str {
    let bytes = value.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        &value[1..value.len() - 1]
    } else {
        value
    }
}

pub fn parse_listen(value: &str) -> Result<SocketAddr, String> {
    if let Ok(addr) = value.parse::<SocketAddr>() {
        return Ok(addr);
    }
    if let Ok(ip) = value.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, 8097));
    }
    Err(format!("invalid listen address {value:?}"))
}

pub fn parse_usize(value: &str, name: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .map_err(|_| format!("invalid {name} {value:?}"))
}

fn parse_secs(value: &str) -> Result<u64, String> {
    let secs = value
        .parse::<u64>()
        .map_err(|_| format!("invalid seconds {value:?}"))?;
    if secs == 0 {
        return Err("seconds must be greater than zero".to_string());
    }
    Ok(secs)
}

/// Parse a byte count: plain digits, optional underscores, and optional binary/decimal suffix.
pub fn parse_size(value: &str) -> Result<u64, String> {
    let cleaned: String = value.chars().filter(|c| *c != '_').collect();
    let cleaned = cleaned.trim();
    let split_at = cleaned
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(cleaned.len());
    let (digits, suffix) = cleaned.split_at(split_at);
    if digits.is_empty() {
        return Err(format!("invalid size {value:?}"));
    }
    let number: u64 = digits
        .parse()
        .map_err(|_| format!("invalid size {value:?}"))?;
    let multiplier: u64 = match suffix.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" => 1_000,
        "kib" => 1024,
        "m" | "mb" => 1_000_000,
        "mib" => 1024 * 1024,
        "g" | "gb" => 1_000_000_000,
        "gib" => 1024 * 1024 * 1024,
        _ => return Err(format!("invalid size suffix in {value:?}")),
    };
    number
        .checked_mul(multiplier)
        .ok_or_else(|| format!("size too large {value:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_listen_parse() {
        assert_eq!(parse_size("217088").unwrap(), 217088);
        assert_eq!(parse_size("212 KiB").unwrap(), 217088);
        assert_eq!(parse_size("50MiB").unwrap(), 50 * 1024 * 1024);
        assert_eq!(parse_size("10_GB").unwrap(), 10_000_000_000);
        assert!(parse_size("5XB").is_err());
        assert_eq!(parse_listen("127.0.0.1").unwrap().port(), 8097);
        assert_eq!(Config::default().listen.port(), 8097);
        assert_eq!(
            parse_listen("127.0.0.1:9000").unwrap().to_string(),
            "127.0.0.1:9000"
        );
        assert!(parse_listen("not-an-address").is_err());
    }

    #[test]
    fn file_settings_and_unknown_key() {
        let mut config = Config::default();
        config
            .apply_file(
                "# comment\nlisten = 127.0.0.1:1234\ndata = \"/tmp/x\"\ntotal_bytes = 1 GiB\n",
            )
            .unwrap();
        assert_eq!(config.listen.port(), 1234);
        assert_eq!(config.data_dir, PathBuf::from("/tmp/x"));
        assert_eq!(config.total_bytes, 1024 * 1024 * 1024);
        assert!(config.apply_file("mystery = 1\n").is_err());
        assert!(config.apply_file("listen\n").is_err());
    }

    #[test]
    fn validation_rejects_bad_limits() {
        let mut config = Config::default();
        assert!(config.validate().is_ok());
        config.total_bytes = 0;
        assert!(config.validate().is_err());
        config = Config::default();
        config.header_bytes = 100;
        assert!(config.validate().is_err());
        config = Config::default();
        config.address_header = "bad header".to_string();
        assert!(config.validate().is_err());
    }
}
