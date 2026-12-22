//! Running as a background service: systemd on Linux, the Service Control Manager on Windows.

use std::path::Path;

#[cfg(unix)]
use anyhow::Result;

/// Name of the service on both systems.
pub const SERVICE_NAME: &str = "lancache";

/// systemd unit for Linux. `{exe}` and `{config}` are filled in by `install`.
pub const SYSTEMD_UNIT: &str = include_str!("../dist/lancache.service");

pub fn systemd_unit(exe: &Path, config: &Path) -> String {
    SYSTEMD_UNIT
        .replace("/usr/local/bin/lancache", &exe.display().to_string())
        .replace("/etc/lancache/lancache.toml", &config.display().to_string())
}

#[cfg(unix)]
pub fn install(config: &Path) -> Result<()> {
    use anyhow::{Context, bail};
    use std::process::Command;
    let exe = std::env::current_exe()?.canonicalize()?;
    let config = config
        .canonicalize()
        .with_context(|| format!("config file {} not found", config.display()))?;
    let unit_path = Path::new("/etc/systemd/system/lancache.service");
    std::fs::write(unit_path, systemd_unit(&exe, &config))
        .with_context(|| format!("writing {} (run with sudo)", unit_path.display()))?;
    // restart (not just start) so a reinstall after an upgrade runs the new program.
    for args in [
        &["daemon-reload"][..],
        &["enable", SERVICE_NAME],
        &["restart", SERVICE_NAME],
    ] {
        let ok = Command::new("systemctl").args(args).status()?.success();
        if !ok {
            bail!("systemctl {} failed", args.join(" "));
        }
    }
    println!("Installed and started. Logs: journalctl -u lancache -f");
    Ok(())
}

#[cfg(unix)]
pub fn uninstall() -> Result<()> {
    use std::process::Command;
    let _ = Command::new("systemctl")
        .args(["disable", "--now", SERVICE_NAME])
        .status();
    let unit_path = Path::new("/etc/systemd/system/lancache.service");
    if unit_path.exists() {
        std::fs::remove_file(unit_path)?;
    }
    let _ = Command::new("systemctl").arg("daemon-reload").status();
    println!("Removed the lancache service. The cache directory was left in place.");
    Ok(())
}

#[cfg(unix)]
pub fn run_as_service(_config: &Path) -> Result<()> {
    anyhow::bail!("`service run` is only used on Windows; on Linux systemd runs `lancache run`")
}

#[cfg(windows)]
pub use self::windows::{install, run_as_service, uninstall};

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::OnceLock;
    use std::time::Duration;

    use anyhow::{Context, Result};
    use windows_service::service::{
        ServiceAccess, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode,
        ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
    };
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
    use windows_service::{define_windows_service, service_dispatcher};

    use super::SERVICE_NAME;
    use crate::config::Config;
    use crate::server::App;

    static CONFIG_PATH: OnceLock<PathBuf> = OnceLock::new();

    define_windows_service!(ffi_service_main, service_main);

    /// Called by the Service Control Manager (`lancache service run`).
    pub fn run_as_service(config: &Path) -> Result<()> {
        let _ = CONFIG_PATH.set(config.to_path_buf());
        service_dispatcher::start(SERVICE_NAME, ffi_service_main)
            .context("this command is started by Windows; use `lancache service install`")?;
        Ok(())
    }

    fn status(state: ServiceState, exit: u32) -> ServiceStatus {
        ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: if state == ServiceState::Running {
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
            } else {
                ServiceControlAccept::empty()
            },
            exit_code: ServiceExitCode::Win32(exit),
            checkpoint: 0,
            wait_hint: Duration::from_secs(10),
            process_id: None,
        }
    }

    fn service_main(_args: Vec<OsString>) {
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let mut tx = Some(tx);
        let handle = match service_control_handler::register(SERVICE_NAME, move |ev| match ev {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                if let Some(tx) = tx.take() {
                    let _ = tx.send(());
                }
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        }) {
            Ok(h) => h,
            Err(e) => {
                tracing::error!("could not register service handler: {e}");
                return;
            }
        };
        let _ = handle.set_service_status(status(ServiceState::Running, 0));
        let result = (|| -> Result<()> {
            let path = CONFIG_PATH.get().context("no config path")?;
            let cfg = Config::load(path)?;
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async move {
                App::new(cfg)
                    .await?
                    .run(async move {
                        let _ = rx.await;
                    })
                    .await
            })
        })();
        let code = match result {
            Ok(()) => 0,
            Err(e) => {
                tracing::error!("lancache stopped: {e:#}");
                1
            }
        };
        let _ = handle.set_service_status(status(ServiceState::Stopped, code));
    }

    fn firewall(args: &[&str]) {
        let _ = Command::new("netsh")
            .args(["advfirewall", "firewall"])
            .args(args)
            .status();
    }

    pub fn install(config: &Path) -> Result<()> {
        let exe = std::env::current_exe()?;
        let config = config
            .canonicalize()
            .with_context(|| format!("config file {} not found", config.display()))?;
        let manager = ServiceManager::local_computer(
            None::<&str>,
            ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
        )
        .context("opening the service manager (run from an Administrator prompt)")?;
        let info = ServiceInfo {
            name: SERVICE_NAME.into(),
            display_name: "lancache-rs LAN download cache".into(),
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            executable_path: exe.clone(),
            launch_arguments: vec![
                "--config".into(),
                config.into_os_string(),
                "service".into(),
                "run".into(),
            ],
            dependencies: vec![],
            account_name: None, // LocalSystem
            account_password: None,
        };
        let access =
            ServiceAccess::CHANGE_CONFIG | ServiceAccess::START | ServiceAccess::QUERY_STATUS;
        // Installing again (for example after an upgrade) updates the existing service.
        let service = match manager.open_service(SERVICE_NAME, access) {
            Ok(existing) => {
                existing
                    .change_config(&info)
                    .context("updating the existing service")?;
                existing
            }
            Err(_) => manager
                .create_service(&info, access)
                .context("creating the service")?,
        };
        service.set_description(
            "Caches Steam, Epic, Battle.net and Windows Update downloads for the LAN.",
        )?;
        let program = format!("program={}", exe.display());
        firewall(&["delete", "rule", "name=lancache"]);
        firewall(&[
            "add",
            "rule",
            "name=lancache",
            "dir=in",
            "action=allow",
            &program,
            "enable=yes",
        ]);
        if service.query_status()?.current_state == ServiceState::Stopped {
            service.start::<&str>(&[]).context("starting the service")?;
        }
        println!(
            "Installed and started the lancache service, and allowed it through Windows Firewall."
        );
        println!("Logs: %ProgramData%\\lancache\\lancache.log");
        Ok(())
    }

    pub fn uninstall() -> Result<()> {
        let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
            .context("opening the service manager (run from an Administrator prompt)")?;
        let service = manager.open_service(
            SERVICE_NAME,
            ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE,
        )?;
        if service.query_status()?.current_state != ServiceState::Stopped {
            let _ = service.stop();
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(500));
                if service.query_status()?.current_state == ServiceState::Stopped {
                    break;
                }
            }
        }
        service.delete()?;
        firewall(&["delete", "rule", "name=lancache"]);
        println!("Removed the lancache service. The cache directory was left in place.");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_paths_are_filled_in() {
        let u = systemd_unit(Path::new("/opt/x/lancache"), Path::new("/srv/l.toml"));
        assert!(u.contains("ExecStart=/opt/x/lancache --config /srv/l.toml run"));
        assert!(u.contains("CAP_NET_BIND_SERVICE"));
    }
}
