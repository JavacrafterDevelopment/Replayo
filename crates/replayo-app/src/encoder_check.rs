//! Finds out which hardware video encoders work, in a second Replayo process.
//!
//! FilmCraft's export offers NVENC, AMF and Quick Sync, and the only way to know that one works is
//! to open an encoder session in the vendor's driver. A driver that faults while doing so would
//! close Replayo with it, so [`run_child`] asks the drivers and [`start`] collects the answers.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

use filmcraft_platform::encoder_check::{Check, answers_come_from_elsewhere, report_working};

use crate::recording_encoder;

/// Starts Replayo as the checking process. The names of the checks follow it.
const CHILD_ARG: &str = "--check-encoders";
const ASKING: &str = "asking ";
const WORKS: &str = "works ";
/// Every check was answered. What the drivers do while the process ends no longer matters.
const DONE: &str = "done";
/// Longest wait for one answer. A driver that takes longer is treated as faulty.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);

/// A second Replayo process that asks a driver something, ended when this is dropped.
pub struct CheckingProcess {
    child: Child,
    pub lines: Receiver<String>,
}

impl CheckingProcess {
    pub fn start(args: &[&str]) -> std::io::Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let (tx, lines) = channel();
        if let Some(stdout) = child.stdout.take() {
            let _ = thread::Builder::new().spawn(move || {
                let lines = BufReader::new(stdout).lines().map_while(Result::ok);
                for line in lines {
                    let _ = tx.send(line);
                }
            });
        }
        Ok(Self { child, lines })
    }
}

impl Drop for CheckingProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Runs the checks named in `args` if this process was started for that.
pub fn run_child(args: &[String]) -> bool {
    let recording = args.iter().any(|a| a == recording_encoder::CHILD_ARG);
    let checks = args.iter().position(|a| a == CHILD_ARG);
    if !recording && checks.is_none() {
        return false;
    }
    // A driver that never answers must not keep this process alive after Replayo has closed.
    let _ = thread::Builder::new().spawn(|| {
        thread::sleep(ANSWER_TIMEOUT * 4);
        std::process::exit(1);
    });
    if recording {
        recording_encoder::answer_trial();
        return true;
    }
    let names = checks.map_or(&[][..], |at| &args[at + 1..]);
    for check in names.iter().filter_map(|n| Check::from_name(n)) {
        say(ASKING, check.name());
        if check.ask() {
            say(WORKS, check.name());
        }
    }
    say(DONE, "");
    true
}

pub fn say(what: &str, check: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{what}{check}");
    let _ = out.flush();
}

/// Starts the checks in the background. Encoders count as missing until they have answered.
pub fn start() {
    answers_come_from_elsewhere();
    let spawned = thread::Builder::new()
        .name("replayo-encoder-check".to_owned())
        .spawn(|| {
            let mut left = Check::ALL.to_vec();
            while !left.is_empty() {
                match ask_in_child(&left) {
                    Outcome::Finished => break,
                    Outcome::Unavailable(err) => {
                        log::warn!("Hardware encoders were not checked: {err}");
                        break;
                    }
                    Outcome::Died(check) => {
                        log::warn!("The {} encoder check failed; not using it", check.name());
                        left = after(&left, check);
                    }
                }
            }
        });
    if let Err(err) = spawned {
        log::warn!("Hardware encoders were not checked: {err}");
    }
}

/// The checks still to do once `failed` has taken its process down.
fn after(checks: &[Check], failed: Check) -> Vec<Check> {
    checks
        .iter()
        .copied()
        .skip_while(|c| *c != failed)
        .skip(1)
        .collect()
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Finished,
    /// The process ended or stopped answering during this check.
    Died(Check),
    Unavailable(String),
}

fn ask_in_child(checks: &[Check]) -> Outcome {
    let mut args = vec![CHILD_ARG];
    args.extend(checks.iter().map(|c| c.name()));
    match CheckingProcess::start(&args) {
        Ok(process) => read_answers(&process.lines),
        Err(err) => Outcome::Unavailable(err.to_string()),
    }
}

/// Passes on what works until the process is done, ends or stops answering.
fn read_answers(lines: &Receiver<String>) -> Outcome {
    let mut asking = None;
    while let Ok(line) = lines.recv_timeout(ANSWER_TIMEOUT) {
        if line == DONE {
            return Outcome::Finished;
        } else if let Some(check) = line.strip_prefix(ASKING).and_then(Check::from_name) {
            asking = Some(check);
        } else if let Some(check) = line.strip_prefix(WORKS).and_then(Check::from_name) {
            log::info!("Hardware encoder available: {}", check.name());
            report_working(check);
        }
    }
    asking.map_or_else(
        || Outcome::Unavailable("the check did not start".to_owned()),
        Outcome::Died,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_check_has_a_name_of_its_own() {
        for check in Check::ALL {
            assert_eq!(Check::from_name(check.name()), Some(check));
        }
        assert_eq!(Check::from_name("nvenc"), None);
    }

    #[test]
    fn checks_continue_after_the_one_that_failed() {
        let left = after(&Check::ALL, Check::ALL[3]);
        assert_eq!(left, Check::ALL[4..]);
        assert!(after(&left, *Check::ALL.last().unwrap()).is_empty());
    }

    #[test]
    fn a_process_that_ends_early_names_the_check_it_was_on() {
        let run = |lines: &[&str]| {
            let (tx, rx) = channel();
            for line in lines {
                tx.send((*line).to_owned()).unwrap();
            }
            drop(tx);
            read_answers(&rx)
        };
        assert_eq!(
            run(&["asking nvenc-h264", "asking nvenc-hevc"]),
            Outcome::Died(Check::NvencHevc)
        );
        assert_eq!(run(&["asking qsv-av1", "done"]), Outcome::Finished);
        assert!(matches!(run(&[]), Outcome::Unavailable(_)));
    }
}
