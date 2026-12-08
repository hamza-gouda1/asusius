// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) Hamza Gouda

#![forbid(unsafe_code)]

use thiserror::Error;

/// Domain and backend error types matching `asusius.core.errors`.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AsusiusError {
    #[error("{0}")]
    Validation(String),
    #[error("{0}")]
    Config(String),
    #[error("{0}")]
    Unsupported(String),
    #[error("{0}")]
    BackendUnavailable(String),
    #[error("{0}")]
    PrivilegeRequired(String),
    #[error("{0}")]
    Backend(String),
    #[error("{0}")]
    Approval(String),
    #[error("{0}")]
    RateLimited(String),
    #[error("{0}")]
    Io(String),
}

impl From<std::io::Error> for AsusiusError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

pub type Result<T> = std::result::Result<T, AsusiusError>;
