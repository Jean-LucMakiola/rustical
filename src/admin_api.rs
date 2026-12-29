use crate::config::{AdminApiConfig, HttpBindConfig};
use crate::shutdown_signal;
use anyhow::{Context, Result, anyhow};
use rustical_admin_api::{AdminSecret, admin_router};
use rustical_store::auth::AuthenticationProvider;
use rustical_store::{AddressbookStore, CalendarStore, PrefixedCalendarStore, ShareStore};
use std::fs::{self, Permissions};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::net::{TcpListener, UnixListener};
use tokio::task::JoinHandle;
use tracing::info;

/// What the admin API needs from the config, already checked
pub struct AdminApi {
    secret: AdminSecret,
    bind: HttpBindConfig,
}

impl AdminApi {
    pub fn from_config(
        config: Option<&AdminApiConfig>,
        public: &HttpBindConfig,
    ) -> Result<Option<Self>> {
        let Some(config) = config else {
            return Ok(None);
        };
        let bind = config.bind_config()?;
        // The second listener on a socket would silently replace the first
        let same = match (&bind, public) {
            (HttpBindConfig::Unix(admin), HttpBindConfig::Unix(public)) => {
                resolve(admin)? == resolve(public)?
            }
            _ => &bind == public,
        };
        if same {
            return Err(anyhow!("admin_api.bind has to differ from http.bind"));
        }
        Ok(Some(Self {
            secret: AdminSecret::from_file(&config.secret_file)?,
            bind,
        }))
    }

    /// Fails if the address is not available
    pub async fn serve(
        self,
        principals: Arc<impl AuthenticationProvider>,
        calendars: Arc<impl CalendarStore>,
        addressbooks: Arc<impl AddressbookStore + PrefixedCalendarStore>,
        shares: Arc<impl ShareStore>,
    ) -> Result<JoinHandle<()>> {
        let app = admin_router(self.secret, principals, calendars, addressbooks, shares);
        Ok(match self.bind {
            HttpBindConfig::Tcp(address) => {
                let listener = TcpListener::bind(&address)
                    .await
                    .with_context(|| format!("Cannot bind admin_api.bind {address}"))?;
                info!("Admin API serving on http://{address}");
                tokio::spawn(async move {
                    axum::serve(listener, app)
                        .with_graceful_shutdown(shutdown_signal())
                        .await
                        .unwrap();
                })
            }
            HttpBindConfig::Unix(path) => {
                let listener = bind_unix(&path)
                    .with_context(|| format!("Cannot bind admin_api.bind {}", path.display()))?;
                // For the owner and the group, whatever the umask is
                fs::set_permissions(&path, Permissions::from_mode(0o660))?;
                info!("Admin API serving on unix://{}", path.display());
                tokio::spawn(async move {
                    axum::serve(listener, app)
                        .with_graceful_shutdown(shutdown_signal())
                        .await
                        .unwrap();
                })
            }
        })
    }
}

fn resolve(socket: &Path) -> Result<PathBuf> {
    let socket = std::path::absolute(socket)?;
    let directory = socket.parent().unwrap_or(&socket);
    let directory = directory
        .canonicalize()
        .with_context(|| format!("Cannot open {}", directory.display()))?;
    Ok(socket
        .file_name()
        .map_or_else(|| directory.clone(), |name| directory.join(name)))
}

/// A socket that a previous run left behind is replaced
pub fn bind_unix(path: &Path) -> Result<UnixListener> {
    if path.exists() {
        if !fs::metadata(path)?.file_type().is_socket() {
            return Err(anyhow!(
                "Path {path} exists and is not a socket",
                path = path.display()
            ));
        }
        fs::remove_file(path)?;
    }
    Ok(UnixListener::bind(path)?)
}
