use std::{env, fs, net::IpAddr, path::PathBuf};

pub(crate) struct Config {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) bridge_key: String,
    pub(crate) cpa_key: String,
    pub(crate) cpa_origin: String,
    pub(crate) phone_ip: Option<IpAddr>,
    pub(crate) live: bool,
}

impl Config {
    pub(crate) fn from_env() -> Result<Self, &'static str> {
        let dir = env::var_os("VOICE_SECRET_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let read = |var, file| {
            env::var(var)
                .ok()
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    dir.as_ref()
                        .and_then(|dir| fs::read_to_string(dir.join(file)).ok())
                        .map(|s| s.trim().to_owned())
                })
                .unwrap_or_default()
        };
        let bridge_key = read("VOICE_BRIDGE_KEY", "bridge_key");
        let cpa_key = read("VOICE_CPA_KEY", "cpa_key");
        if bridge_key.len() < 32 {
            return Err("Configure bridge_key or VOICE_BRIDGE_KEY (at least 32 characters).");
        }
        if cpa_key.is_empty() {
            return Err("Configure cpa_key or VOICE_CPA_KEY.");
        }
        if bridge_key == cpa_key {
            return Err("The bridge and CPA credentials must differ.");
        }
        let phone_ip = env::var("VOICE_CLIENT_ICE_IP")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| s.parse().map_err(|_| "Invalid VOICE_CLIENT_ICE_IP."))
            .transpose()?;
        let live = match env::var("VOICE_MODE").as_deref() {
            Err(_) | Ok("") | Ok("live") => true,
            Ok("frameless_bidi") => false,
            Ok(_) => return Err("VOICE_MODE must be live or frameless_bidi."),
        };
        Ok(Self {
            host: env::var("VOICE_HOST").unwrap_or_else(|_| "127.0.0.1".to_owned()),
            port: env::var("VOICE_PORT")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(8347),
            bridge_key,
            cpa_key,
            cpa_origin: env::var("CPA_ORIGIN")
                .unwrap_or_else(|_| "http://127.0.0.1:8317".to_owned()),
            phone_ip,
            live,
        })
    }
}
