//! shared reqwest client constructors; callers needing other proxy, redirect or tls policy build their own.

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

/// clients for the local daemon: no proxy, no redirects.
pub(crate) fn loopback_blocking(timeout: Duration) -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .context("build loopback http client")
}

pub(crate) fn loopback_async(timeout: Duration) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .context("build loopback http client")
}
