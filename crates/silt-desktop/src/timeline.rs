//! How long the app took to show the UI, step by step, in `startup.log` in
//! its data dir. A window app has no console on Windows, so this file is
//! where the steps can be read there.

use std::fmt::Display;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

pub const LOG: &str = "startup.log";

struct Timeline {
    began: Instant,
    written: Mutex<Written>,
}

#[derive(Default)]
struct Written {
    /// The steps marked before the log's file was known.
    early: Vec<String>,
    file: Option<File>,
}

static TIMELINE: OnceLock<Timeline> = OnceLock::new();

/// Starts the clock the steps are measured from.
pub fn begin() {
    TIMELINE.get_or_init(|| Timeline { began: Instant::now(), written: Mutex::default() });
}

/// Writes the steps to `dir`'s log from now on, the ones before first,
/// replacing the last launch's.
pub fn write_to(dir: &Path) {
    let Some(timeline) = TIMELINE.get() else {
        return;
    };
    let file = std::fs::create_dir_all(dir).and_then(|()| File::create(dir.join(LOG)));
    let mut written = timeline.written.lock().expect("lock");
    match file {
        Ok(mut file) => {
            for line in written.early.drain(..) {
                let _ = file.write_all(line.as_bytes());
            }
            written.file = Some(file);
        }
        Err(error) => eprintln!("silt-desktop: could not write {LOG}: {error}"),
    }
}

/// Notes that `step` happened, with the time since the app started.
pub fn mark(step: impl Display) {
    let Some(timeline) = TIMELINE.get() else {
        return;
    };
    let line = line(timeline.began.elapsed().as_millis(), &step);
    eprint!("silt-desktop: {line}");
    let mut written = timeline.written.lock().expect("lock");
    match &mut written.file {
        Some(file) => {
            let _ = file.write_all(line.as_bytes());
        }
        None => written.early.push(line),
    }
}

/// Tells the app once the UI shows a thread, or after five seconds that it
/// shows none, as loading its page says nothing of when its threads show.
pub const SHOWN_SCRIPT: &str = r#"(() => {
  const began = performance.now()
  const look = () => {
    const shows = document.querySelector('a[href^="/t/"]') ? 'a thread' : performance.now() - began > 5000 ? 'no thread' : ''
    if (shows) location.href = 'silt://startup/shown?shows=' + encodeURIComponent(shows)
    else requestAnimationFrame(look)
  }
  look()
})()"#;

/// What the UI said it shows, from the link `SHOWN_SCRIPT` sends.
pub fn shown_of(link: &tauri::Url) -> Option<String> {
    if link.scheme() != "silt" || link.host_str() != Some("startup") || link.path() != "/shown" {
        return None;
    }
    let shows = link.query_pairs().find(|(name, _)| name == "shows").map(|(_, value)| value.into_owned())?;
    matches!(shows.as_str(), "a thread" | "no thread").then(|| format!("the UI shows {shows}"))
}

fn line(millis: u128, step: &impl Display) -> String {
    format!("{millis:>7} ms  {step}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_is_its_time_then_what_it_was() {
        assert_eq!(line(42, &"the window shows"), "     42 ms  the window shows\n");
    }

    #[test]
    fn only_the_ui_s_own_word_on_what_it_shows_is_noted() {
        let shown = |text: &str| shown_of(&tauri::Url::parse(text).expect("url"));
        assert_eq!(shown("silt://startup/shown?shows=a%20thread").as_deref(), Some("the UI shows a thread"));
        assert_eq!(shown("silt://startup/shown?shows=no+thread").as_deref(), Some("the UI shows no thread"));
        assert_eq!(shown("silt://startup/shown?shows=anything"), None);
        assert_eq!(shown("silt://view/?list=all"), None);
    }
}
