use std::io;
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum UnpackError {
    /// No password fits (also returned per attempt while passwords are tried).
    #[error("password needed")]
    PasswordNeeded,
    #[error("archive entry points outside the target folder: {0}")]
    UnsafePath(String),
    #[error("archive entry is a symbolic link: {0}")]
    Symlink(String),
    #[error("already exists: {}", .0.display())]
    Exists(PathBuf),
    #[error("broken archive: {0}")]
    Archive(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl UnpackError {
    /// A data error while a password is set is most likely a wrong password (ZipCrypto checks only one
    /// byte up front, RAR4 and 7z find out from the checksum).
    pub(crate) fn data(password: Option<&str>, message: impl ToString) -> Self {
        match password {
            Some(_) => Self::PasswordNeeded,
            None => Self::Archive(message.to_string()),
        }
    }
}
