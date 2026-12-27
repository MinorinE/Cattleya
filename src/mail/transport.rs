//! Read-only multi-provider IMAP TLS transport, MIME decoding, and new-mail monitoring.

mod auth;
mod mime;
mod session;
#[cfg(test)]
mod tests;

use std::time::SystemTime;

pub(super) fn receive(
    account: &super::Account,
    credential: &[u8],
    live: bool,
    current: &dyn Fn() -> bool,
    deliver: &mut dyn FnMut(Vec<super::Incoming>),
) -> super::Checked<()> {
    if !current() {
        return Ok(());
    }

    let (host, port) = account.endpoint();
    let inputs = auth::ValidatedInputs::parse(host, port, &account.address, account.provider, credential)?;
    let Some(transport) = auth::connect_tls(inputs.host, inputs.port, live, current)? else {
        return Ok(());
    };

    session::run(
        transport,
        account,
        &inputs,
        live,
        current,
        deliver,
        &super::extract::detect,
        &SystemTime::now,
        session::Config::production(),
    )
}
