use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Data,
    Policy,
    Adb,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Q2Error {
    pub kind: ErrorKind,
    pub message: String,
}

impl Q2Error {
    pub fn data(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Data,
            message: message.into(),
        }
    }

    pub fn policy(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Policy,
            message: message.into(),
        }
    }

    pub fn adb(message: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Adb,
            message: message.into(),
        }
    }
}

impl fmt::Display for Q2Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Q2Error {}

pub type Result<T> = std::result::Result<T, Q2Error>;
