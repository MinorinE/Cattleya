//! Keep the controlling IUnknown alive for the lifetime of the subscription.
//! A source name is a filter, never a session identity.
use super::{mpsc, Arc, Interface, Mutex, Ordering, Signal, TRACK_ID};
use windows::core::IUnknown;

#[derive(Clone, Copy)]
pub(super) enum Event { Media, Playback, Timeline }

pub(super) type Source = Arc<Mutex<bool>>;

pub(super) struct Subscription {
    identity: Option<IUnknown>,
    source: Source,
}

impl Subscription {
    pub(super) fn new(identity: Option<IUnknown>) -> Self {
        Self { identity, source: Arc::new(Mutex::new(true)) }
    }

    pub(super) fn keep(&self, next: Option<&IUnknown>, live: bool, keep_idle: bool) -> bool {
        live && (keep_idle || self.identity.as_ref().zip(next)
            .is_some_and(|(a, b)| a.as_raw() == b.as_raw()))
    }

    pub(super) fn accepts(&self, source: &Source) -> bool {
        Arc::ptr_eq(&self.source, source)
    }

    pub(super) fn listener(&self, tx: &mpsc::Sender<Signal>, event: Event) -> impl Fn() + Send + 'static {
        let source = self.source.clone();
        let tx = tx.clone();
        move || {
            // Retirement and early seek invalidation must be indivisible.
            let active = source.lock().unwrap_or_else(|e| e.into_inner());
            if !*active { return; }
            if matches!(event, Event::Media) { TRACK_ID.fetch_add(1, Ordering::Relaxed); }
            let _ = tx.send(Signal::Event(source.clone(), event));
        }
    }

    pub(super) fn retire(&self) {
        *self.source.lock().unwrap_or_else(|e| e.into_inner()) = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::smtc::{Session, TypedEventHandler};

    #[test]
    fn same_app_new_com_object_rebinds_even_when_old_session_is_live() -> windows::core::Result<()> {
        // Two in-process COM stubs. No real SMTC manager, player or callbacks.
        let a = TypedEventHandler::<Session, Session>::new(|_, _| Ok(()));
        let b = TypedEventHandler::<Session, Session>::new(|_, _| Ok(()));
        let mut active = Subscription::new(Some(a.cast::<IUnknown>()?));
        let (tx, rx) = mpsc::channel();
        let late = active.listener(&tx, Event::Media);
        let old = active.listener(&tx, Event::Playback);
        old();
        assert!(active.keep(Some(&a.cast::<IUnknown>()?), true, false));
        assert!(!active.keep(None, true, false));
        assert!(!active.keep(Some(&a.cast::<IUnknown>()?), false, false));
        let next = b.cast::<IUnknown>()?;
        assert!(!active.keep(Some(&next), true, false));
        active.retire();
        active = Subscription::new(Some(next));
        assert!(active.keep(Some(&b.cast::<IUnknown>()?), true, false));
        let Ok(Signal::Event(stale, _)) = rx.try_recv() else { panic!("missing queued event") };
        assert!(!active.accepts(&stale));
        late();
        assert!(rx.try_recv().is_err());
        active.listener(&tx, Event::Timeline)();
        let Ok(Signal::Event(fresh, Event::Timeline)) = rx.try_recv() else { panic!("missing fresh event") };
        assert!(active.accepts(&fresh));
        Ok(())
    }
}
