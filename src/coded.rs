// SPDX-License-Identifier: MIT OR Apache-2.0
//! A typed `CODE: message` error.
//!
//! Plan / store failures that carry an error code used to be plain strings with
//! an uppercase `CODE: ` prefix, and the MCP layer parsed the prefix back out.
//! Rewording a message could silently turn the code into `INTERNAL`. This type
//! keeps the code as data; `Display` still renders `CODE: message` so the CLI
//! output is unchanged, and MCP reads the code with `downcast_ref`.

use std::fmt;

/// An error with an explicit code (`VERSION_CONFLICT`, `VALIDATION`, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodedError {
    pub code: &'static str,
    pub message: String,
}

impl CodedError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for CodedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for CodedError {}

/// Build an `anyhow::Error` carrying an explicit code.
pub fn coded(code: &'static str, message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(CodedError::new(code, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displays_code_and_message() {
        let err = coded("VERSION_CONFLICT", "#1 changed");
        assert_eq!(err.to_string(), "VERSION_CONFLICT: #1 changed");
        assert_eq!(
            err.downcast_ref::<CodedError>().map(|e| e.code),
            Some("VERSION_CONFLICT")
        );
    }

    #[test]
    fn survives_context_wrapping() {
        let err = coded("NOT_FOUND", "task #9 not found").context("while updating");
        assert_eq!(
            err.downcast_ref::<CodedError>().map(|e| e.code),
            Some("NOT_FOUND")
        );
    }
}
