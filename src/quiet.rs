//! What a service that breaks down says. It is another's code and works with a connection's key, so its last words
//! may be the key: `called with s3cr3t` from a careless `unwrap`. Rust prints them where the application's log goes,
//! before anybody can catch the panic. While a service is at work only the place is printed.
//!
//! A service that gives work to a thread or a task of its own has left this one, and is out of its reach.

use std::cell::Cell;
use std::io::Write;
use std::pin::Pin;
use std::sync::Once;
use std::task::{Context, Poll};

use crate::service::Pending;

thread_local! {
    static IS_AT_WORK: Cell<bool> = const { Cell::new(false) };
}

/// Puts the hook before those that are there. It is the process's, and changes nothing for any other panic.
pub(crate) fn listen() {
    static ONCE: Once = Once::new();

    ONCE.call_once(|| {
        let others = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            if !IS_AT_WORK.get() {
                return others(panic);
            }
            let place = panic.location().map(ToString::to_string).unwrap_or_default();
            let _ = writeln!(
                std::io::stderr(),
                "Email: a connection's service broke down at {place}. What it said isn't written here, since it may \
                 hold the connection's key"
            );
        }));
    });
}

/// Runs `work` of a service.
pub(crate) fn quietly<T>(work: impl FnOnce() -> T) -> T {
    struct Before(bool);

    impl Drop for Before {
        fn drop(&mut self) {
            IS_AT_WORK.set(self.0);
        }
    }

    let _before = Before(IS_AT_WORK.replace(true));
    work()
}

/// The same for work that waits in between.
pub(crate) struct Quietly<'a, T>(pub(crate) Pending<'a, T>);

impl<T> Future for Quietly<'_, T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<T> {
        quietly(|| self.0.as_mut().poll(context))
    }
}
