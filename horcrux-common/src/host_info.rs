//! Local host calls without child processes.
use nix::libc;

pub fn machine() -> Result<String, String> {
    let mut info = std::mem::MaybeUninit::<libc::utsname>::uninit();
    // SAFETY: uname initializes the whole structure on success, including a terminated machine name.
    unsafe {
        if libc::uname(info.as_mut_ptr()) != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(
            std::ffi::CStr::from_ptr(info.assume_init().machine.as_ptr())
                .to_string_lossy()
                .into_owned(),
        )
    }
}

pub fn syslog(priority: i32, message: &str) {
    let message = std::ffi::CString::new(message.replace('\0', " ")).expect("NUL replaced");
    // SAFETY: static format with one string argument, valid until syslog returns.
    unsafe { libc::syslog(libc::LOG_USER | priority, c"%s".as_ptr(), message.as_ptr()) }
}
