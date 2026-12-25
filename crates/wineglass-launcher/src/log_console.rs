use crate::game_identity::GameIdentity;
use anyhow::{Context, Result};
use wineglass_launcher::LogTarget;
#[cfg(any(windows, target_os = "linux", test))]
#[path = "log_console_filter.rs"]
mod filter;
#[cfg(any(windows, target_os = "linux", test))]
#[path = "log_console_view.rs"]
mod view;

#[cfg(any(windows, target_os = "linux"))]
pub fn open(target: LogTarget, link: Option<&str>, identity: &GameIdentity) -> Result<()> {
    use std::process::{Command, Stdio};
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("--log-view")
        .arg(target.encode())
        .stdin(Stdio::null());
    if let Some(link) = link {
        command.arg(link);
    }
    identity.configure(&mut command);
    let mut child = command
        .spawn()
        .context("Could not start the Wineglass log viewer")?;
    std::thread::Builder::new()
        .name("log-view-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        })
        .context("Could not watch the Wineglass log viewer")?;
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn open(_: LogTarget, _: Option<&str>, _: &GameIdentity) -> Result<()> {
    Ok(())
}

#[cfg(any(windows, target_os = "linux"))]
pub fn run(target: LogTarget, link: Option<&str>) -> Result<()> {
    #[cfg(target_os = "linux")]
    anyhow::ensure!(link.is_none(), "Close links are not supported on Linux");
    #[cfg(windows)]
    let close_link = link.and_then(|name| crate::console_close::ViewerCloseLink::open(name).ok());
    #[cfg(windows)]
    let close_requests_game = close_link.is_some();
    #[cfg(not(windows))]
    let close_requests_game = false;
    let paths = directories::ProjectDirs::from("", "Wineglass", "Wineglass")
        .context("No Wineglass logs directory")?;
    let mut view = view::LogView::new(
        paths.data_local_dir().join("logs"),
        target,
        std::time::Instant::now(),
    );
    view.close_requests_game = close_requests_game;
    #[cfg(windows)]
    view.watch_worker(target.pid);
    crate::native::run_window(
        crate::native::WindowKind::GameLog,
        move |ctx, _| {
            view.paint(ctx);
            Default::default()
        },
        move || {
            #[cfg(windows)]
            if let Some(link) = &close_link {
                link.signal();
            }
        },
    )
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn run(_: LogTarget, _: Option<&str>) -> Result<()> {
    anyhow::bail!("The separate game log window is not supported on this platform")
}
