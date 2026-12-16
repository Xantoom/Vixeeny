// SPDX-License-Identifier: GPL-3.0-or-later
//! The HTTPS client of the updates and the problem reports: one pool of connections and one set of limits.

use std::sync::OnceLock;
use std::time::Duration;

pub use ureq;

/// The client every request goes through (HTTPS only, every step bounded in time).
pub fn agent() -> ureq::Agent {
    static SHARED: OnceLock<ureq::Agent> = OnceLock::new();
    SHARED.get_or_init(build_agent).clone()
}

fn build_agent() -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        .tls_config(
            TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build(),
        )
        .timeout_connect(Some(Duration::from_secs(15)))
        // A server that takes the request and never answers must not hold the check or the download forever.
        .timeout_send_request(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(60)))
        .https_only(true)
        .user_agent(concat!("Vixeeny/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}
