//! Logs what FilmCraft works on in the background, above all exports: when each job starts, how it
//! gets on and how it ends.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use filmcraft_engine::Job;
use filmcraft_export::{Progress, Report};

const EVERY: Duration = Duration::from_secs(10);

struct Watched {
    id: u64,
    name: String,
    progress: Arc<Progress>,
    result: Arc<Mutex<Option<Result<Report, String>>>>,
    started: Instant,
    told: Instant,
    ended: bool,
}

#[derive(Default)]
pub struct JobLog {
    jobs: Vec<Watched>,
}

impl JobLog {
    /// Call it often, with the jobs FilmCraft lists now.
    pub fn follow(&mut self, listed: &[Job]) {
        for job in listed {
            if self.jobs.iter().all(|known| known.id != job.id) {
                let name = format!("FilmCraft job {} ({:?}, {})", job.id, job.kind, job.label);
                log::info!("{name} started");
                self.jobs.push(Watched {
                    id: job.id,
                    name,
                    progress: Arc::clone(&job.progress),
                    result: Arc::clone(&job.result),
                    started: Instant::now(),
                    told: Instant::now(),
                    ended: false,
                });
            }
        }
        for job in self.jobs.iter_mut().filter(|job| !job.ended) {
            job.tell();
        }
        // An ended job is remembered for as long as it is listed, to not take it for a new one.
        self.jobs.retain(|known| !known.ended || listed.iter().any(|job| job.id == known.id));
    }
}

impl Watched {
    fn tell(&mut self) {
        let secs = self.started.elapsed().as_secs_f64();
        let name = &self.name;
        if self.progress.finished.load(Ordering::Relaxed) {
            self.ended = true;
            let result = self.result.lock().unwrap_or_else(PoisonError::into_inner).clone();
            match result {
                Some(Ok(report)) => log::info!("{name} finished after {secs:.1} s: {}", describe(&report)),
                Some(Err(err)) => log::error!("{name} failed after {secs:.1} s: {err}"),
                None => log::info!("{name} ended after {secs:.1} s"),
            }
        } else if self.told.elapsed() >= EVERY {
            self.told = Instant::now();
            let status = self.progress.status.lock().unwrap_or_else(PoisonError::into_inner).clone();
            log::info!("{name} is at {:.0}% after {secs:.0} s {status}", self.progress.fraction() * 100.0);
        }
    }
}

fn describe(report: &Report) -> String {
    let mut text = format!(
        "{} frames, {:.1} s, {:.1} MB, {:.0} frames a second, encoder {}, {}",
        report.frames,
        report.seconds,
        report.bytes as f64 / f64::from(1 << 20),
        report.render_fps,
        report.encoder.as_deref().unwrap_or("none"),
        report.path
    );
    for warning in &report.warnings {
        text += &format!("; warning: {warning}");
    }
    text
}

#[cfg(test)]
mod tests {
    use filmcraft_engine::JobKind;

    use super::*;

    #[test]
    fn a_job_is_followed_once_until_it_leaves_the_list() {
        let job = Job::new(7, "clip.mp4".into(), JobKind::Export);
        let mut log = JobLog::default();
        log.follow(std::slice::from_ref(&job));
        log.follow(std::slice::from_ref(&job));
        assert_eq!((log.jobs.len(), log.jobs[0].ended), (1, false));
        // It may leave the list before its end was seen.
        log.follow(&[]);
        assert_eq!(log.jobs.len(), 1);
        *job.result.lock().unwrap() = Some(Err("disk full".into()));
        job.progress.finished.store(true, Ordering::Relaxed);
        log.follow(std::slice::from_ref(&job));
        assert!(log.jobs[0].ended);
        log.follow(&[]);
        assert!(log.jobs.is_empty());
    }
}
