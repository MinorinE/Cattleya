//! Personal email codes. Only the account editor persists data. Mail bodies and
//! codes never belong in configuration, diagnostics or generic notification history.
mod account;
mod extract;
mod history;
mod worker;

pub(crate) use extract::{client, toast, ToastCode};
mod outlook;
mod transport;
mod engine;

use std::time::SystemTime;

pub(crate) use engine::{apply, clear_session, copy, drain, enqueue, expire, notification_status, open,
    prepare_reload, refresh, shutdown, snapshot, settings_changed, authorize, cancel_auth, auth_status,
    WM_READY, EXPIRY_TIMER};

pub(crate) type Checked<T> = Result<T, &'static str>;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Provider {
    #[default]
    Qq,
    Outlook,
    Gmail,
    Custom,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Account {
    pub(crate) id: u64,
    pub(crate) provider: Provider,
    pub(crate) address: String,
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) webmail: String,
    pub(crate) client_id: String,
    pub(crate) live: bool,
    pub(crate) sealed: Vec<u8>,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Profile {
    pub(crate) accounts: Vec<Account>,
}

// A verified absence (notification-only setup) must never trigger a second
// disk read after the rest of an explicit reload has already been committed.
pub(crate) enum ProfileSource {
    Current,
    Checked(Option<Profile>),
}

// The worker sends only a match and a short, display-safe service label.
pub(super) struct Incoming {
    pub(super) identity: String,
    pub(super) service: String,
    pub(super) code: String,
    pub(super) received: SystemTime,
}

#[derive(Clone)]
pub(crate) struct Row {
    pub(crate) id: u64,
    pub(crate) service: String,
    pub(crate) account: String,
    pub(crate) code: String,
    pub(crate) time: String,
    pub(crate) can_open: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Snapshot {
    pub(crate) rows: Vec<Row>,
    pub(crate) revision: u64,
    pub(crate) status: &'static str,
    pub(crate) busy: bool,
    pub(crate) can_open: bool,
    pub(crate) copied: Option<u64>,
}
