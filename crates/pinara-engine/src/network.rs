//! App-wide HTTP policy. Only configure individual clients and child processes.
use std::sync::RwLock;

use pinara_core::{ProcessRequest, settings::NetworkProxy};
use tokio::process::Command;

#[derive(Clone)]
pub(crate) enum Proxy {
    System,
    Direct,
    Custom(String),
}

static PROXY: RwLock<Proxy> = RwLock::new(Proxy::System);

pub fn set_proxy(mode: NetworkProxy) {
    let proxy = match mode {
        NetworkProxy::System => Proxy::System,
        NetworkProxy::Direct => Proxy::Direct,
        NetworkProxy::Custom { host, port } => {
            let host = if host.contains(':') {
                format!("[{host}]")
            } else {
                host
            };
            Proxy::Custom(format!("http://{host}:{port}"))
        }
    };
    *PROXY.write().expect("proxy lock") = proxy;
}

pub(crate) fn proxy() -> Proxy {
    PROXY.read().expect("proxy lock").clone()
}

const PROXY_VARS: [&str; 6] = [
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
];

impl Proxy {
    fn environment(&self) -> (Vec<&'static str>, Vec<(&'static str, String)>) {
        let bypass = ["NO_PROXY", "no_proxy"];
        match self {
            Self::System => (Vec::new(), system_overrides()),
            Self::Direct => (
                PROXY_VARS.to_vec(),
                bypass.map(|key| (key, "*".into())).to_vec(),
            ),
            Self::Custom(url) => (
                bypass.to_vec(),
                PROXY_VARS.iter().map(|&key| (key, url.clone())).collect(),
            ),
        }
    }

    pub(crate) fn configure_process(&self, request: &mut ProcessRequest) {
        let (remove, set) = self.environment();
        request
            .environment_removals
            .extend(remove.into_iter().map(std::ffi::OsString::from));
        for (key, value) in set {
            request
                .environment_overrides
                .insert(key.into(), value.into());
        }
    }

    pub(crate) fn configure_git(&self, cmd: &mut Command) {
        // Git's own http.proxy can take precedence over the environment.
        match self {
            Self::Direct => {
                cmd.args(["-c", "http.proxy="]);
            }
            Self::Custom(url) => {
                cmd.arg("-c").arg(format!("http.proxy={url}"));
            }
            Self::System => {}
        }
        let (remove, set) = self.environment();
        for key in remove {
            cmd.env_remove(key);
        }
        cmd.envs(set);
    }
}

#[cfg(not(windows))]
fn system_overrides() -> Vec<(&'static str, String)> {
    Vec::new()
}

// Match the HTTP client's precedence. curl and Git do not read Internet Settings.
#[cfg(windows)]
fn system_overrides() -> Vec<(&'static str, String)> {
    if PROXY_VARS
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()))
    {
        return Vec::new();
    }
    let Ok(settings) = windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
    else {
        return Vec::new();
    };
    if settings.get_u32("ProxyEnable").ok() != Some(1) {
        return Vec::new();
    }
    let Ok(server) = settings.get_string("ProxyServer") else {
        return Vec::new();
    };
    let bypass = if std::env::var_os("NO_PROXY").is_none() {
        settings.get_string("ProxyOverride").ok()
    } else {
        None
    };
    windows_overrides(&server, bypass.as_deref())
}

#[cfg(any(windows, test))]
fn windows_overrides(server: &str, bypass: Option<&str>) -> Vec<(&'static str, String)> {
    let mut vars = Vec::new();
    for (scheme, key) in [("http", "http_proxy"), ("https", "https_proxy")] {
        let address = if server.contains('=') {
            server
                .split(';')
                .filter_map(|part| part.split_once('='))
                .find(|(name, _)| name.trim().eq_ignore_ascii_case(scheme))
                .map(|(_, value)| value.trim())
        } else {
            Some(server.trim())
        };
        if let Some(value) = address.filter(|v| !v.is_empty()) {
            let url = if value.contains("://") {
                value.to_owned()
            } else {
                format!("http://{value}")
            };
            vars.push((key, url));
        }
    }
    if let Some(bypass) = bypass {
        let hosts = bypass
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|host| match host {
                "<local>" => "localhost,127.0.0.1,::1",
                _ => host.strip_prefix("*.").unwrap_or(host),
            })
            .collect::<Vec<_>>()
            .join(",");
        if !hosts.is_empty() {
            vars.push(("no_proxy", hosts));
        }
    }
    vars
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinara_core::TaskId;
    use std::ffi::OsStr;

    #[test]
    fn proxy_direct_bypasses_inherited_and_git_proxies() {
        let mut request = ProcessRequest::new(TaskId(0), "curl.exe", ".");
        Proxy::Direct.configure_process(&mut request);
        for key in PROXY_VARS {
            assert!(request.environment_removals.contains(&key.into()));
        }
        assert_eq!(request.environment_overrides[OsStr::new("NO_PROXY")], "*");
        let mut git = Command::new("git");
        Proxy::Direct.configure_git(&mut git);
        assert!(git.as_std().get_args().any(|arg| arg == "http.proxy="));
        assert!(git.as_std().get_envs().any(|(key, value)| {
            key.eq_ignore_ascii_case("no_proxy") && value == Some(OsStr::new("*"))
        }));
    }

    #[test]
    fn proxy_custom_overrides_environment_and_git_config() {
        let proxy = Proxy::Custom("http://proxy.example:8080".into());
        let mut request = ProcessRequest::new(TaskId(0), "curl.exe", ".");
        proxy.configure_process(&mut request);
        for key in PROXY_VARS {
            assert_eq!(
                request.environment_overrides[OsStr::new(key)],
                "http://proxy.example:8080"
            );
        }
        for key in ["no_proxy", "NO_PROXY"] {
            assert!(request.environment_removals.contains(&key.into()));
        }
        let mut git = Command::new("git");
        proxy.configure_git(&mut git);
        assert!(
            git.as_std()
                .get_args()
                .any(|arg| arg == "http.proxy=http://proxy.example:8080")
        );
    }

    #[test]
    fn proxy_windows_supports_shared_and_per_protocol_servers() {
        assert_eq!(
            windows_overrides("localhost:8080", None),
            [
                ("http_proxy", "http://localhost:8080".into()),
                ("https_proxy", "http://localhost:8080".into()),
            ]
        );
        assert_eq!(
            windows_overrides("http=a:1; https=b:2;ftp=c:3", Some("*.example.org;<local>")),
            [
                ("http_proxy", "http://a:1".into()),
                ("https_proxy", "http://b:2".into()),
                ("no_proxy", "example.org,localhost,127.0.0.1,::1".into()),
            ]
        );
    }
}
