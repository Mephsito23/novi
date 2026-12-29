//! Platform-specific files, editor handles and child lifetimes.
use anyhow::{Context, Result};
use std::{env, fs::OpenOptions, io, path::PathBuf, process::Stdio};

pub fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .or_else(|| {
            if cfg!(windows) {
                env::var_os("USERPROFILE")
            } else {
                None
            }
        })
        .map(PathBuf::from)
        .context("HOME is required")
}
pub fn bash() -> PathBuf {
    #[cfg(unix)]
    {
        "/bin/bash".into()
    }
    #[cfg(windows)]
    {
        if let Some(p) = env::var_os("NOVI_BASH")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            return p;
        }
        let root = env::var_os("ProgramFiles")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| r"C:\Program Files".into());
        root.join(r"Git\bin\bash.exe")
    }
}
pub fn private_file() -> OpenOptions {
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts
}
// A stalled pipe writer must never hold Rust's global stdout lock at exit.
pub fn independent_stdout() -> io::Result<std::fs::File> {
    #[cfg(unix)]
    let handle = {
        use std::os::fd::AsFd;
        io::stdout().as_fd().try_clone_to_owned()?
    };
    #[cfg(windows)]
    let handle = {
        use std::os::windows::io::AsHandle;
        io::stdout().as_handle().try_clone_to_owned()?
    };
    Ok(handle.into())
}

pub fn editor_stdout() -> io::Result<Stdio> {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        Ok(io::stderr().as_fd().try_clone_to_owned()?.into())
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsHandle;
        Ok(io::stderr().as_handle().try_clone_to_owned()?.into())
    }
}
pub fn same_display() -> bool {
    #[cfg(unix)]
    {
        matches!((nix::unistd::ttyname(io::stdout()),nix::unistd::ttyname(io::stderr())),(Ok(a),Ok(b)) if a==b)
    }
    #[cfg(windows)]
    {
        use std::io::IsTerminal;
        io::stdout().is_terminal() && io::stderr().is_terminal()
    }
}
#[cfg(windows)]
pub fn job(child: &tokio::process::Child) -> io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::*;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let process = child
        .raw_handle()
        .ok_or_else(|| io::Error::other("missing process handle"))?;
    // SAFETY: null parameters request a new unnamed non-inheritable job. Transfer
    // its sole handle to OwnedHandle after checking for null. Both handles and
    // the typed limits buffer remain valid for the synchronous Windows calls.
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let handle = OwnedHandle::from_raw_handle(raw);
        if SetInformationJobObject(
            handle.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        ) == 0
            || AssignProcessToJobObject(handle.as_raw_handle(), process) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(handle)
    }
}
