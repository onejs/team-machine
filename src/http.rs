//! timeout-only reqwest clients; callers needing proxy, redirect or tls policy build their own.

use std::time::Duration;

use anyhow::{Context, Result};

pub(crate) fn blocking(timeout: Duration) -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(timeout)
        .build()
        .context("build http client")
}

pub(crate) fn asynchronous(timeout: Duration) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .context("build http client")
}
