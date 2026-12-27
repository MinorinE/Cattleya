//! Bounded worker-to-UI messages. Dropping a queue invalidates every sender,
//! including TLS operations still waiting for their system timeout.
use super::{outlook, transport, Account, Checked, Incoming, Provider, ToastCode};
use crate::quota::Sensitive;
use std::{sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc::{self, Receiver, SyncSender}},
    thread, time::{Duration, Instant}};
use windows::Win32::{Foundation::{HWND, LPARAM, WPARAM}, UI::WindowsAndMessaging::PostMessageW};

pub(super) enum Event {
    Delivery(u64, Vec<Incoming>),
    Status(u64, &'static str),
    Finished(Checked<()>),
    Rotated(Account, Vec<u8>),
    Toast(ToastCode),
    Database(&'static str),
    Authorized(Checked<(Account, Vec<u8>)>),
}

#[derive(Clone)]
struct Sender {
    channel: SyncSender<Event>,
    running: Arc<AtomicBool>,
    hwnd: isize,
}

impl Sender {
    fn current(&self) -> bool { self.running.load(Ordering::Acquire) }

    fn post(&self, event: Event) -> bool {
        if !self.current() || self.channel.try_send(event).is_err() { return false; }
        unsafe { PostMessageW(HWND(self.hwnd as _), super::WM_READY, WPARAM(0), LPARAM(0)) }.is_ok()
    }
}

pub(super) struct Queue {
    pub(super) events: Receiver<Event>,
    send: Sender,
    threads: Vec<thread::JoinHandle<()>>,
}

impl Drop for Queue {
    fn drop(&mut self) {
        self.send.running.store(false, Ordering::Release);
        for job in &self.threads { job.thread().unpark(); }
    }
}

impl Queue {
    pub(super) fn new(hwnd: HWND) -> Self {
        let (channel, events) = mpsc::sync_channel(64);
        let send = Sender { channel, running: Arc::new(AtomicBool::new(true)), hwnd: hwnd.0 as isize };
        Self { events, send, threads: Vec::new() }
    }

    pub(super) fn post(&self, event: Event) { self.send.post(event); }

    fn spawn(&mut self, name: &str, job: impl FnOnce(Sender) + Send + 'static) -> Checked<()> {
        self.threads.retain(|t| !t.is_finished());
        let tx = self.send.clone();
        let handle = thread::Builder::new().name(name.into()).stack_size(2 * 1024 * 1024)
            .spawn(move || { if tx.current() { job(tx); } }).map_err(|_| "无法创建邮箱线程")?;
        self.threads.push(handle);
        Ok(())
    }

    pub(super) fn authorize(&mut self, account: Account) -> Checked<()> {
        self.spawn("mail-authorize", move |tx| {
            let result = outlook::authorize(&account, &|| tx.current()).and_then(|token| replacement(account, token));
            tx.post(Event::Authorized(result));
        })
    }

    pub(super) fn check(&mut self, accounts: Vec<Account>) -> Checked<()> {
        // Sequential checks limit the number of simultaneous parses and TLS handshakes.
        self.spawn("mail-check", move |tx| {
            let mut result = Ok(());
            for mut account in accounts {
                if !tx.current() { return; }
                if let Err(reason) = receive(&mut account, &tx, false) { result = Err(reason); }
            }
            tx.post(Event::Finished(result));
        })
    }

    pub(super) fn listen(&mut self, mut account: Account) -> Checked<()> {
        self.spawn("mail-listen", move |tx| {
            let mut delay = 30u64;
            while tx.current() {
                let started = Instant::now();
                match receive(&mut account, &tx, true) {
                    Err(reason) => {
                        if !tx.post(Event::Status(account.id, reason)) { break; }
                        // A bad password/consent must be fixed by the user, not retried in a loop.
                        if ["授权", "凭据", "密码", "认证", "登录", "证书"].iter().any(|s| reason.contains(*s)) { break; }
                    }
                    Ok(()) if !tx.current() => break,
                    Ok(()) => { tx.post(Event::Status(account.id, "正在重新连接邮箱")); }
                }
                if started.elapsed() >= Duration::from_secs(120) { delay = 5; }
                if tx.current() { thread::park_timeout(Duration::from_secs(delay)); }
                delay = (delay * 2).min(300);
            }
        })
    }
}

fn replacement(mut account: Account, token: Sensitive<u8>) -> Checked<(Account, Vec<u8>)> {
    let previous = std::mem::take(&mut account.sealed);
    account.set_secret(&token.0)?;
    Ok((account, previous))
}

fn receive(account: &mut Account, tx: &Sender, live: bool) -> Checked<()> {
    if account.sealed.is_empty() { return Err("请先完成邮箱授权"); }
    let credential = if account.provider == Provider::Outlook {
        let (access, renewed) = outlook::access(account, &account.secret()?.0, &|| tx.current())?;
        if let Some(renewed) = renewed {
            let (updated, old) = replacement(account.clone(), renewed)?;
            if !tx.post(Event::Rotated(updated.clone(), old)) { return Err("邮箱队列繁忙"); }
            *account = updated;
        }
        access
    } else { account.secret()? };
    if !tx.current() { return Err("查收已取消"); }
    transport::receive(account, &credential.0, live, &|| tx.current(), &mut |batch| {
        tx.post(Event::Delivery(account.id, batch));
    })
}
