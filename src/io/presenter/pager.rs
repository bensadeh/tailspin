use crate::io::routing::{DefaultPagerOptions, PagerCommand};
use anyhow::Result;
use shared_child::SharedChild;
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::sync::Arc;
use tempfile::TempPath;
use thiserror::Error;

pub struct Pager {
    path: TempPath,
    options: PagerOptions,
}

pub enum PagerOptions {
    Default(DefaultPagerOptions),
    Custom(PagerCommand),
}

#[derive(Debug, Error)]
pub enum PagerError {
    #[error("Could not set up signal handler")]
    SignalSetup(#[source] std::io::Error),

    #[error("Could not run pager")]
    CommandSpawn(#[source] std::io::Error),

    #[error("Could not wait for pager")]
    Wait(#[source] std::io::Error),

    #[error("Pager exited with non-zero status: {0}")]
    NonZeroExit(ExitStatus),
}

impl Pager {
    pub const fn new(path: TempPath, options: PagerOptions) -> Self {
        Self { path, options }
    }

    /// The temp file moves into the returned `PagerChild`, so it lives
    /// exactly as long as the pager can still read it.
    pub fn spawn(self) -> Result<PagerChild> {
        platform::ignore_sigint().map_err(PagerError::SignalSetup)?;

        let mut command = match &self.options {
            PagerOptions::Default(options) => get_default_pager_command(options, &self.path),
            PagerOptions::Custom(custom) => {
                get_custom_pager_command(custom.command.clone(), custom.args.clone(), &self.path)
            }
        };

        let child = SharedChild::spawn(&mut command).map_err(PagerError::CommandSpawn)?;

        Ok(PagerChild {
            child: Arc::new(child),
            _path: self.path,
        })
    }
}

pub struct PagerChild {
    child: Arc<SharedChild>,
    _path: TempPath,
}

impl PagerChild {
    pub fn waiter(&self) -> PagerWaiter {
        PagerWaiter(self.child.clone())
    }

    pub fn kill(&self) {
        let _ = self.child.kill();
    }
}

/// Waits for the pager from another thread while `PagerChild` retains the
/// ability to kill it.
pub struct PagerWaiter(Arc<SharedChild>);

impl PagerWaiter {
    pub fn wait(self) -> Result<()> {
        let status = self.0.wait().map_err(PagerError::Wait)?;

        if status.success() || platform::interrupted_by_user(status) {
            Ok(())
        } else {
            Err(PagerError::NonZeroExit(status).into())
        }
    }
}

fn get_default_pager_command(options: &DefaultPagerOptions, path: &Path) -> Command {
    let program = &options.pager.command;
    let args = &options.pager.args;
    let name = Path::new(program).file_name().unwrap_or_default();
    let is_less = if cfg!(windows) {
        name.eq_ignore_ascii_case("less") || name.eq_ignore_ascii_case("less.exe")
    } else {
        name == "less"
    };

    let mut cmd = Command::new(program);
    if is_less {
        cmd.env("LESSSECURE", "1");
        if options.follow {
            cmd.arg("+F");
        }
        cmd.args(["--ignore-case", "--RAW-CONTROL-CHARS"]);
    }
    cmd.args(args);
    if is_less && !args.iter().any(|arg| arg == "--") {
        cmd.arg("--");
    }
    cmd.arg(path);
    cmd
}

fn get_custom_pager_command(command: String, args: Vec<String>, path: &Path) -> Command {
    let replaced_args = replace_file_placeholder(args, &path.to_string_lossy());

    let mut cmd = Command::new(command);

    cmd.args(replaced_args);

    cmd
}

fn replace_file_placeholder(args: Vec<String>, path: &str) -> Vec<String> {
    args.into_iter().map(|arg| arg.replace("[FILE]", path)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn less_retains_follow_and_user_options_before_the_file() {
        let options = DefaultPagerOptions {
            follow: true,
            pager: PagerCommand {
                command: "less".into(),
                args: vec!["-S".into(), "--".into()],
            },
        };
        let cmd = get_default_pager_command(&options, Path::new("sample log"));

        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            ["+F", "--ignore-case", "--RAW-CONTROL-CHARS", "-S", "--", "sample log"]
        );
    }
}

#[cfg(unix)]
mod platform {
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    // Registering this handler makes Ctrl+C (sent to the whole process group) stop at
    // the pager instead of killing tspin. The flag is never read; the handler stays
    // installed for the rest of the process.
    pub fn ignore_sigint() -> std::io::Result<()> {
        signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::new(AtomicBool::new(false))).map(|_| ())
    }

    pub fn interrupted_by_user(status: ExitStatus) -> bool {
        const SIGINT: i32 = 2;
        status.signal() == Some(SIGINT)
    }
}

#[cfg(windows)]
mod platform {
    use std::process::ExitStatus;

    pub fn ignore_sigint() -> std::io::Result<()> {
        Ok(())
    }

    pub fn interrupted_by_user(_status: ExitStatus) -> bool {
        false
    }
}
