//! Escape held a second on a real keyboard stops the agent (ADR 0161),
//! seen by a listen-only event tap on its own thread's run loop. Quartz
//! gives events from the HID system, the keyboard's, a source process of
//! 0; anything a process posts, Silt's own input and an agent's alike,
//! carries that process's id and is left out, so no program can set the
//! stop off or hold it back by posting Escape up.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes, kCFRunLoopDefaultMode};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventMask, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType,
};
use silt_computer::host::Hold;

use super::QuartzError;
use super::keys::ESCAPE;

/// What the tap's callback sees, owned by the watch's thread.
struct State {
    hold: Hold,
    began: Instant,
    tap: Option<CFRetained<CFMachPort>>,
}

impl State {
    fn now_ms(&self) -> u64 {
        u64::try_from(self.began.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

/// Watches for Escape held. Dropping it stops it.
pub struct EscapeWatch {
    stop: Arc<AtomicBool>,
}

impl EscapeWatch {
    /// How often it looks for a hold that has lasted.
    const TICK: Duration = Duration::from_millis(40);

    /// Starts watching; `held` runs once, on the watch's own thread.
    pub fn start(held: impl FnOnce() + Send + 'static) -> Result<Self, QuartzError> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let (ready, started) = mpsc::channel();
        std::thread::Builder::new()
            .name("silt-escape-watch".into())
            .spawn(move || watch(&stopping, &ready, held))
            .map_err(|error| QuartzError::Watch(error.to_string()))?;
        started.recv().map_err(|_| QuartzError::Watch("its thread ended".into()))??;
        Ok(Self { stop })
    }
}

impl Drop for EscapeWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn watch(stop: &AtomicBool, ready: &mpsc::Sender<Result<(), QuartzError>>, held: impl FnOnce()) {
    let state = Box::into_raw(Box::new(State { hold: Hold::default(), began: Instant::now(), tap: None }));
    let mask: CGEventMask = (1 << CGEventType::KeyDown.0) | (1 << CGEventType::KeyUp.0);
    // SAFETY: `state` lives until after the tap is invalidated below, and
    // the callback runs only on this thread, inside its run loop.
    let tap = unsafe {
        CGEvent::tap_create(
            // Only root may tap at the HID level.
            CGEventTapLocation::SessionEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::ListenOnly,
            mask,
            Some(on_event),
            state.cast::<c_void>(),
        )
    };
    let Some(tap) = tap else {
        let _ = ready.send(Err(QuartzError::Watch("macOS refused the event tap; Silt needs Accessibility".into())));
        // SAFETY: no tap was made, so nothing else holds it.
        drop(unsafe { Box::from_raw(state) });
        return;
    };
    // SAFETY: no callback runs until the run loop does.
    unsafe { (*state).tap = Some(tap.clone()) };
    let source = CFMachPort::new_run_loop_source(None, Some(&tap), 0);
    let run_loop = CFRunLoop::current();
    // SAFETY: the run loop modes are the framework's own constants.
    let (common, default) = unsafe { (kCFRunLoopCommonModes, kCFRunLoopDefaultMode) };
    if let (Some(run_loop), Some(source)) = (&run_loop, &source) {
        run_loop.add_source(Some(source), common);
    } else {
        let _ = ready.send(Err(QuartzError::Watch("the tap has no run loop source".into())));
        tap.invalidate();
        // SAFETY: the tap is invalidated, so its callback can't run again.
        drop(unsafe { Box::from_raw(state) });
        return;
    }
    let _ = ready.send(Ok(()));
    let mut held = Some(held);
    while !stop.load(Ordering::SeqCst) {
        CFRunLoop::run_in_mode(default, EscapeWatch::TICK.as_secs_f64(), false);
        // SAFETY: the callback isn't running: this thread is here.
        let stops = unsafe { (*state).hold.stops((*state).now_ms()) };
        if stops {
            if let Some(held) = held.take() {
                held();
            }
            break;
        }
    }
    CGEvent::tap_enable(&tap, false);
    if let (Some(run_loop), Some(source)) = (run_loop, source) {
        run_loop.remove_source(Some(&source), common);
    }
    tap.invalidate();
    // SAFETY: the tap is invalidated and off the run loop: nothing else
    // reaches `state` now.
    drop(unsafe { Box::from_raw(state) });
}

unsafe extern "C-unwind" fn on_event(
    _: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    state: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: the watch's thread passed its state, and runs this callback
    // only while it isn't touching it.
    let state = unsafe { &mut *state.cast::<State>() };
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        if let Some(tap) = &state.tap {
            CGEvent::tap_enable(tap, true);
        }
        return event.as_ptr();
    }
    // SAFETY: Quartz passes a valid event.
    let read = unsafe { event.as_ref() };
    let field = |field| CGEvent::integer_value_field(Some(read), field);
    let from_keyboard = field(CGEventField::EventSourceUnixProcessID) == 0;
    if from_keyboard && field(CGEventField::KeyboardEventKeycode) == i64::from(ESCAPE) {
        let now = state.now_ms();
        state.hold.key(kind == CGEventType::KeyDown, now);
    }
    event.as_ptr()
}
