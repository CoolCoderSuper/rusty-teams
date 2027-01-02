//! The mute switch of the system's default microphone, as PulseAudio or PipeWire report it.
//! The desktop flips it for the keyboard's mic-mute key and its own volume controls, and a
//! call follows it.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use libpulse_binding::callbacks::ListResult;
use libpulse_binding::context::subscribe::InterestMaskSet;
use libpulse_binding::context::{Context, FlagSet, State};
use libpulse_binding::mainloop::api::Mainloop as MainloopApi;
use libpulse_binding::mainloop::events::io::FlagSet as IoEventFlagSet;
use libpulse_binding::mainloop::standard::{IterateResult, Mainloop};
use libpulse_binding::time::MicroSeconds;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// The server resolves this to whatever the default source is at the time of the call.
const DEFAULT_SOURCE: &str = "@DEFAULT_SOURCE@";
const FALLBACK_POLL: Duration = Duration::from_millis(50);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const RECONNECT_DELAY: Duration = Duration::from_secs(5);

/// Non-blocking `eventfd` used to wake a blocked PulseAudio mainloop or reconnect wait on drop.
struct WakeFd(OwnedFd);

impl WakeFd {
    fn new() -> Option<Self> {
        // SAFETY: `eventfd` takes plain integer arguments and returns a new owned fd or -1.
        let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        // SAFETY: `fd >= 0` is a freshly created file descriptor owned by this struct.
        Some(Self(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    fn raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    fn signal(&self) {
        let value: u64 = 1;
        loop {
            // SAFETY: `value` is a valid 8-byte buffer and `self.0` is an open eventfd.
            let n = unsafe {
                libc::write(
                    self.0.as_raw_fd(),
                    (&value as *const u64).cast(),
                    std::mem::size_of::<u64>(),
                )
            };
            if n < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
    }

    fn drain(&self) {
        let mut value: u64 = 0;
        loop {
            // SAFETY: `value` is a valid 8-byte buffer and `self.0` is an open non-blocking eventfd.
            let n = unsafe {
                libc::read(
                    self.0.as_raw_fd(),
                    (&mut value as *mut u64).cast(),
                    std::mem::size_of::<u64>(),
                )
            };
            if n < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            if n <= 0 {
                break;
            }
        }
    }
}

/// Wakes and stops the watcher thread promptly when dropped.
pub struct MicMuteWatch {
    stop: Arc<AtomicBool>,
    wake: Option<Arc<WakeFd>>,
}

impl Drop for MicMuteWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(wake) = &self.wake {
            wake.signal();
        }
    }
}

/// One reading of the switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    pub muted: bool,
    /// The switch of the same microphone was flipped. False for the first reading and when
    /// another microphone became the default: nobody flipped anything then.
    pub flipped: bool,
}

/// Sends the switch as it is now, then again each time it changes. Nothing is sent while no
/// sound server answers.
pub fn watch() -> (MicMuteWatch, UnboundedReceiver<Reading>) {
    let (sender, receiver) = unbounded_channel();
    let stop = Arc::new(AtomicBool::new(false));
    let wake = WakeFd::new().map(Arc::new);
    let thread_stop = Arc::clone(&stop);
    let thread_wake = wake.clone();
    let spawned = std::thread::Builder::new()
        .name("mic-mute-watch".into())
        .spawn(move || {
            let mut last = None;
            while !stopped(&thread_stop, &sender) {
                // The sound server restarts on some logins and device changes.
                follow(&thread_stop, thread_wake.as_ref(), &sender, &mut last);
                wait(&thread_stop, thread_wake.as_ref(), &sender, RECONNECT_DELAY);
            }
        });
    if let Err(error) = spawned {
        log::warn!("the call does not follow the system microphone switch: {error}");
    }
    (MicMuteWatch { stop, wake }, receiver)
}

fn stopped(stop: &AtomicBool, sender: &UnboundedSender<Reading>) -> bool {
    stop.load(Ordering::SeqCst) || sender.is_closed()
}

fn wait(
    stop: &AtomicBool,
    wake: Option<&Arc<WakeFd>>,
    sender: &UnboundedSender<Reading>,
    duration: Duration,
) {
    let until = Instant::now() + duration;
    let Some(wake) = wake else {
        while Instant::now() < until && !stopped(stop, sender) {
            std::thread::sleep(FALLBACK_POLL);
        }
        return;
    };
    while !stopped(stop, sender) {
        let Some(remaining) = until.checked_duration_since(Instant::now()) else {
            return;
        };
        if remaining.is_zero() {
            return;
        }
        let timeout_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd {
            fd: wake.raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to a single valid `pollfd` struct with an open eventfd.
        let ready = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if ready > 0 {
            if (pfd.revents & libc::POLLIN) != 0 {
                wake.drain();
            } else if (pfd.revents & (libc::POLLERR | libc::POLLNVAL)) != 0 {
                std::thread::sleep(FALLBACK_POLL.min(remaining));
            }
        } else if ready < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            std::thread::sleep(FALLBACK_POLL.min(remaining));
        }
    }
}

/// One connection to the sound server, until it ends or the watch stops.
fn follow(
    stop: &AtomicBool,
    wake: Option<&Arc<WakeFd>>,
    sender: &UnboundedSender<Reading>,
    last: &mut Option<(String, bool)>,
) {
    let Some(mut mainloop) = Mainloop::new() else {
        return;
    };
    let wake_io = wake.and_then(|wake| {
        let fd = wake.raw_fd();
        let drain_wake = Arc::clone(wake);
        mainloop.new_io_event(
            fd,
            IoEventFlagSet::INPUT,
            Box::new(move |_, _, _| {
                drain_wake.drain();
            }),
        )
    });
    let Some(mut context) = Context::new(&mainloop, "rusty-teams-mic-mute") else {
        return;
    };
    if context.connect(None, FlagSet::NOAUTOSPAWN, None).is_err() {
        return;
    }
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    loop {
        match context.get_state() {
            State::Ready => break,
            State::Failed | State::Terminated => {
                context.disconnect();
                return;
            }
            _ => {}
        }
        if stopped(stop, sender) {
            context.disconnect();
            return;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            context.disconnect();
            return;
        };
        if remaining.is_zero() {
            context.disconnect();
            return;
        }
        let step = if wake_io.is_some() {
            remaining
        } else {
            remaining.min(FALLBACK_POLL)
        };
        let timeout_us = step.as_micros().clamp(1, i32::MAX as u128) as u64;
        if mainloop
            .prepare(Some(MicroSeconds(timeout_us)))
            .and_then(|()| mainloop.poll())
            .and_then(|_| mainloop.dispatch())
            .is_err()
        {
            context.disconnect();
            return;
        }
    }

    // A source changed (its mute switch) or the server did (another default source).
    let changed = Arc::new(AtomicBool::new(true));
    let on_event = Arc::clone(&changed);
    context.set_subscribe_callback(Some(Box::new(move |_, _, _| {
        on_event.store(true, Ordering::Relaxed);
    })));
    let subscription = context.subscribe(InterestMaskSet::SOURCE | InterestMaskSet::SERVER, |_| {});

    let muted = Arc::new(std::sync::Mutex::new(None::<(String, bool)>));
    let mut query = None;
    while !stopped(stop, sender) {
        let now = muted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some((source, now)) = now
            && let Some(reading) = next_report(last, source, now)
            && sender.send(reading).is_err()
        {
            break;
        }
        // Check readiness before starting a new introspect query: calling into libpulse on a
        // Failed/Terminated context returns NULL and panics inside `Operation::from_raw`.
        if !matches!(context.get_state(), State::Ready) {
            break;
        }
        if changed.swap(false, Ordering::Relaxed) {
            let answer = Arc::clone(&muted);
            // An earlier answer still on its way arrives too; the later one wins.
            query = Some(context.introspect().get_source_info_by_name(
                DEFAULT_SOURCE,
                move |item| {
                    if let ListResult::Item(source) = item {
                        *answer
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((
                            source.name.as_deref().unwrap_or_default().to_owned(),
                            source.mute,
                        ));
                    }
                },
            ));
        }
        if wake_io.is_some() {
            if !matches!(mainloop.iterate(true), IterateResult::Success(_)) {
                break;
            }
        } else {
            let _ = mainloop.iterate(false);
            std::thread::sleep(FALLBACK_POLL);
        }
    }
    drop(query);
    drop(subscription);
    context.set_subscribe_callback(None);
    context.disconnect();
}

/// The reading to send when `muted` is news: the first one, another default microphone, or a
/// flip of the same one.
fn next_report(last: &mut Option<(String, bool)>, source: String, muted: bool) -> Option<Reading> {
    let reading = match last.as_ref() {
        Some((known, was)) if *known == source => (*was != muted).then_some(Reading {
            muted,
            flipped: true,
        }),
        _ => Some(Reading {
            muted,
            flipped: false,
        }),
    };
    *last = Some((source, muted));
    reading
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_reading_and_every_change_are_reported_once() {
        let mut last = None;
        let mut next = |source: &str, muted| next_report(&mut last, source.to_owned(), muted);
        let reading = |muted, flipped| Some(Reading { muted, flipped });
        assert_eq!(next("laptop", false), reading(false, false));
        assert_eq!(next("laptop", false), None);
        assert_eq!(next("laptop", true), reading(true, true));
        assert_eq!(next("laptop", true), None);
        // Another default microphone is a fresh reading, not a flip.
        assert_eq!(next("headset", false), reading(false, false));
        assert_eq!(next("headset", true), reading(true, true));
        assert_eq!(next("laptop", true), reading(true, false));
    }

    #[test]
    fn wait_returns_promptly_when_wake_fd_is_signaled() {
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(WakeFd::new().expect("eventfd"));
        let (sender, _receiver) = unbounded_channel();

        let thread_stop = Arc::clone(&stop);
        let thread_wake = Arc::clone(&wake);
        let start = Instant::now();
        let handle = std::thread::spawn(move || {
            wait(
                &thread_stop,
                Some(&thread_wake),
                &sender,
                Duration::from_secs(5),
            );
        });
        std::thread::sleep(Duration::from_millis(20));
        stop.store(true, Ordering::SeqCst);
        wake.signal();
        handle.join().expect("wait thread");
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "wait should wake immediately on eventfd signal, took {:?}",
            start.elapsed()
        );
    }

    /// Needs a running sound server and `pactl`, and flips the default microphone's switch
    /// for a moment: `cargo test -p app-base linux_mic_mute -- --ignored`.
    #[test]
    #[ignore]
    fn the_watch_reports_the_default_source_switch_live() {
        let pactl = |arguments: &[&str]| {
            let output = std::process::Command::new("pactl")
                .args(arguments)
                .output()
                .expect("pactl");
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        let read = || pactl(&["get-source-mute", DEFAULT_SOURCE]).contains("yes");
        let set = |muted: bool| {
            pactl(&[
                "set-source-mute",
                DEFAULT_SOURCE,
                if muted { "1" } else { "0" },
            ]);
        };
        let before = read();
        let (_watch, mut readings) = watch();
        let mut next = || {
            let until = std::time::Instant::now() + Duration::from_secs(3);
            loop {
                if let Ok(reading) = readings.try_recv() {
                    return Some((reading.muted, reading.flipped));
                }
                if std::time::Instant::now() > until {
                    return None;
                }
                std::thread::sleep(FALLBACK_POLL);
            }
        };
        assert_eq!(next(), Some((before, false)));
        set(!before);
        let flipped = next();
        set(before);
        let restored = next();
        assert_eq!(
            (flipped, restored),
            (Some((!before, true)), Some((before, true)))
        );
        assert_eq!(read(), before);
    }
}
