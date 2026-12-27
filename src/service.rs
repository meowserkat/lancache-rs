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
const UNIT_PATH: &str = "/etc/systemd/system/lancache.service";

/// Whether the installed service uses this config file.
#[cfg(unix)]
pub fn installed_for(config: &Path) -> bool {
    let config = config.canonicalize().unwrap_or(config.to_path_buf());
    std::fs::read_to_string(UNIT_PATH)
        .is_ok_and(|unit| unit.contains(&format!(" --config {} ", config.display())))
}

/// Whether a folder may be handed to the service.
#[cfg(unix)]
fn check_folder(dir: &Path) -> Result<()> {
    use anyhow::bail;
    let text = dir.to_str().unwrap_or("");
    // It goes into a systemd unit, where other characters have a meaning.
    let plain = |c: char| c.is_alphanumeric() || "/._-+@".contains(c);
    if !dir.is_absolute() || !text.chars().all(plain) {
        bail!("use a full path without spaces or special characters, like /mnt/games/lancache");
    }
    const SYSTEM: [&str; 15] = [
        "bin", "boot", "dev", "etc", "home", "lib", "lib64", "proc", "root", "run", "sbin", "sys",
        "tmp", "usr", "var",
    ];
    // These hold other things too, so only a folder inside them.
    const SHARED: [&str; 4] = ["media", "mnt", "opt", "srv"];
    let mut parts = text.split('/').filter(|p| !p.is_empty());
    let top = parts.next().unwrap_or("");
    let alone = parts.next().is_none();
    if top.is_empty() || SYSTEM.contains(&top) || (alone && SHARED.contains(&top)) {
        bail!(
            "{} can't be used by the service; use a folder like /mnt/games/lancache",
            dir.display()
        );
    }
    Ok(())
}

/// Let the sandboxed service write to a folder outside `/var/cache/lancache`.
#[cfg(unix)]
pub fn allow_folder(dir: &Path) -> Result<()> {
    use anyhow::{Context, bail};
    use std::os::unix::fs::MetadataExt;
    use std::process::Command;
    check_folder(dir)?;
    std::fs::create_dir_all(dir)
        .with_context(|| format!("creating {} (run with sudo)", dir.display()))?;
    let dir = dir.canonicalize()?;
    check_folder(&dir)?;
    // The service's user only exists while it runs, but owns its default cache folder.
    let owner = std::fs::metadata("/var/cache/lancache")
        .context("install and start the service first: sudo lancache setup")?;
    std::os::unix::fs::chown(&dir, Some(owner.uid()), Some(owner.gid()))
        .with_context(|| format!("changing the owner of {} (run with sudo)", dir.display()))?;

    let drop_in = Path::new("/etc/systemd/system/lancache.service.d/cache-folder.conf");
    let mut text = std::fs::read_to_string(drop_in).unwrap_or_else(|_| "[Service]\n".into());
    // "-": the service still starts when the disk is not there.
    let line = format!("ReadWritePaths=-{}\n", dir.display());
    if !text.contains(&line) {
        text.push_str(&line);
        std::fs::create_dir_all(drop_in.parent().unwrap())?;
        std::fs::write(drop_in, text).with_context(|| format!("writing {}", drop_in.display()))?;
    }
    for args in [&["daemon-reload"][..], &["restart", SERVICE_NAME]] {
        if !Command::new("systemctl").args(args).status()?.success() {
            bail!("systemctl {} failed", args.join(" "));
        }
    }
    println!(
        "The service may now use {}. Pick it as the cache folder on the admin page.",
        dir.display()
    );
    Ok(())
}

#[cfg(unix)]
pub fn install(config: &Path) -> Result<()> {
    use anyhow::{Context, bail};
    use std::process::Command;
    let exe = std::env::current_exe()?.canonicalize()?;
    let config = config
        .canonicalize()
        .with_context(|| format!("config file {} not found", config.display()))?;
    let unit_path = Path::new(UNIT_PATH);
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
    let unit_path = Path::new(UNIT_PATH);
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
        Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceControl,
        ServiceControlAccept, ServiceErrorControl, ServiceExitCode, ServiceFailureActions,
        ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceState, ServiceStatus,
        ServiceType,
    };
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
    use windows_service::{define_windows_service, service_dispatcher};

    use super::SERVICE_NAME;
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
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async move {
                App::open(path)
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

    /// Have Windows start the service again when it crashes or stops with an error: after 5 and
    /// 10 seconds, then every minute. A normal stop is left alone.
    fn restart_on_failure(service: &Service) -> windows_service::Result<()> {
        let restart = |secs| ServiceAction {
            action_type: ServiceActionType::Restart,
            delay: Duration::from_secs(secs),
        };
        service.update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(24 * 3600)),
            reboot_msg: None,
            command: None,
            actions: Some(vec![restart(5), restart(10), restart(60)]),
        })?;
        service.set_failure_actions_on_non_crash_failures(true)
    }

    /// New folders in ProgramData let every user add files. The service runs as LocalSystem and
    /// reads its settings and admin password here, so only let users read. Well-known SIDs,
    /// because group names are translated: SYSTEM, Administrators, Users.
    fn protect_folder(dir: &Path) -> Result<()> {
        for args in [
            &["/setowner", "*S-1-5-32-544"][..],
            // Drops entries set on the folder itself, which removing inheritance would keep.
            &["/reset"],
            &[
                "/inheritance:r",
                "/grant:r",
                "*S-1-5-18:(OI)(CI)F",
                "*S-1-5-32-544:(OI)(CI)F",
                "*S-1-5-32-545:(OI)(CI)RX",
            ],
        ] {
            let status = Command::new("icacls")
                .arg(dir)
                .args(args)
                .arg("/q")
                .status()?;
            anyhow::ensure!(
                status.success(),
                "icacls could not protect {}",
                dir.display()
            );
        }
        Ok(())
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
                config.clone().into_os_string(),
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
        restart_on_failure(&service).context("setting the service to restart after a crash")?;
        // Only our own folder: a config kept elsewhere may share its folder with other things.
        let ours = crate::config::default_config_path();
        if let Some(dir) = ours.parent()
            && dir.canonicalize().ok().as_deref() == config.parent()
        {
            protect_folder(dir)?;
        }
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

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Needs an Administrator, as on CI.
        #[test]
        fn users_cannot_add_files_to_the_data_folder() {
            let access = ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE;
            if ServiceManager::local_computer(None::<&str>, access).is_err() {
                eprintln!("skipped: not an Administrator");
                return;
            }
            let dir = tempfile::tempdir().unwrap();
            // An entry set on the folder itself must not survive.
            let status = Command::new("icacls")
                .arg(dir.path())
                .args(["/grant", "*S-1-1-0:(OI)(CI)F"])
                .status()
                .unwrap();
            assert!(status.success());
            protect_folder(dir.path()).unwrap();
            // SDDL uses the same short names in every language.
            let saved = dir.path().join("acl.txt");
            let status = Command::new("icacls")
                .arg(dir.path())
                .arg("/save")
                .arg(&saved)
                .status()
                .unwrap();
            assert!(status.success());
            let bytes = std::fs::read(&saved).unwrap();
            let (pairs, _) = bytes.as_chunks::<2>();
            let utf16: Vec<u16> = pairs.iter().map(|b| u16::from_le_bytes(*b)).collect();
            let sddl = String::from_utf16_lossy(&utf16);
            // Three entries, none inherited; Users may only read and run (0x1200a9).
            assert_eq!(sddl.matches("(A;").count(), 3, "{sddl}");
            assert!(sddl.contains("(A;OICI;0x1200a9;;;BU)"), "{sddl}");
        }

        /// Uses a service of its own that is never started. Needs an Administrator, as on CI.
        #[test]
        fn service_restarts_after_a_crash() {
            let access = ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE;
            let Ok(manager) = ServiceManager::local_computer(None::<&str>, access) else {
                eprintln!("skipped: not an Administrator");
                return;
            };
            let name = format!("lancache-test-{}", std::process::id());
            let info = ServiceInfo {
                name: name.clone().into(),
                display_name: name.into(),
                service_type: ServiceType::OWN_PROCESS,
                start_type: ServiceStartType::OnDemand,
                error_control: ServiceErrorControl::Normal,
                executable_path: std::env::current_exe().unwrap(),
                launch_arguments: vec![],
                dependencies: vec![],
                account_name: None,
                account_password: None,
            };
            let access = ServiceAccess::CHANGE_CONFIG
                | ServiceAccess::QUERY_CONFIG
                | ServiceAccess::START
                | ServiceAccess::DELETE;
            let service = manager.create_service(&info, access).unwrap();
            let set = restart_on_failure(&service);
            let actions = service.get_failure_actions();
            let on_error = service.get_failure_actions_on_non_crash_failures();
            service.delete().unwrap();

            set.unwrap();
            let delays: Vec<_> = actions
                .unwrap()
                .actions
                .unwrap()
                .iter()
                .map(|a| (a.action_type, a.delay.as_secs()))
                .collect();
            let restart = ServiceActionType::Restart;
            assert_eq!(delays, [(restart, 5), (restart, 10), (restart, 60)]);
            assert!(on_error.unwrap());
        }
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
        assert!(u.contains("StateDirectory=lancache"));
    }

    #[cfg(unix)]
    #[test]
    fn folders_for_the_service() {
        for ok in ["/mnt/games", "/srv/lancache", "/data"] {
            assert!(check_folder(Path::new(ok)).is_ok(), "{ok}");
        }
        for bad in [
            "/",
            "games",
            "/etc/x",
            "/home/me/games",
            "/var/log",
            "/mnt/a b",
            "/mnt/a\nUser=root",
            "/mnt/%h",
        ] {
            assert!(check_folder(Path::new(bad)).is_err(), "{bad}");
        }
    }
}
