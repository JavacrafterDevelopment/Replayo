//! Finds out which hardware video encoders work, in a second Replayo process.
//!
//! FilmCraft's export offers NVENC, AMF and Quick Sync, and the only way to know that one works is
//! to open an encoder session in the vendor's driver. A driver that faults while doing so would
//! close Replayo with it, so [`run_child`] asks the drivers and [`start`] collects the answers.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

use filmcraft_platform::encoder_check::{Check, answers_come_from_elsewhere, report_working};

use crate::{APP_VERSION, log_file, recording_encoder};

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
        let pid = child.id();
        log::info!("Started checking process {pid}: {}", args.join(" "));
        let (tx, lines) = channel();
        if let Some(stdout) = child.stdout.take() {
            let _ = thread::Builder::new().spawn(move || {
                let lines = BufReader::new(stdout).lines().map_while(Result::ok);
                for line in lines {
                    if !log_file::forward(pid, &line) {
                        let _ = tx.send(line);
                    }
                }
            });
        }
        Ok(Self { child, lines })
    }

    /// How the process ended, or that it did not, when it stopped answering.
    pub fn ending(&mut self) -> String {
        // Windows may still be writing its report about a crash.
        let asked = Instant::now();
        while asked.elapsed() < Duration::from_secs(2) {
            match self.child.try_wait() {
                Ok(Some(status)) => return describe_exit(status.code()),
                Ok(None) => thread::sleep(Duration::from_millis(50)),
                Err(err) => return format!("nothing is known about the process: {err}"),
            }
        }
        "the process did not answer in time".to_owned()
    }
}

fn describe_exit(code: Option<i32>) -> String {
    let Some(code) = code else {
        return "the process was ended".to_owned();
    };
    let what = match code as u32 {
        0xC000_0005 => " (it used memory that is not its own)",
        0xC000_0409 => " (it stopped itself after finding damaged memory)",
        0xC000_0374 => " (its memory was damaged)",
        0xC000_00FD => " (it ran out of stack)",
        0xC000_001D => " (the processor lacks an instruction)",
        _ => "",
    };
    format!("the process ended with code {:#x}{what}", code as u32)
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
    log_file::start_forwarding(APP_VERSION);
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
        let started = Instant::now();
        let works = check.ask();
        log::info!(
            "{} {} after {} ms",
            check.name(),
            if works { "works" } else { "is not there" },
            started.elapsed().as_millis()
        );
        if works {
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
        Ok(mut process) => {
            let outcome = read_answers(&process.lines);
            if outcome != Outcome::Finished {
                log::error!("The encoder check stopped: {}", process.ending());
            }
            outcome
        }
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
    fn a_crash_is_named() {
        let code = |code: u32| describe_exit(Some(code.cast_signed()));
        assert!(code(0xC000_0005).contains("0xc0000005 (it used memory"));
        assert_eq!(code(1), "the process ended with code 0x1");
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
