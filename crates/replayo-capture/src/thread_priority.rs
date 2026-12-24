//! Keeps capture threads running on time while a game uses every processor core.

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Threading::{
        AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
    };
    use windows::core::{PCWSTR, w};

    /// Raises the priority of the thread that made it until it is dropped there.
    pub struct Raised(Option<HANDLE>);

    pub fn raise(task: PCWSTR) -> Raised {
        let mut index = 0;
        // SAFETY: `task` is a constant string and `index` outlives the call.
        match unsafe { AvSetMmThreadCharacteristicsW(task, &mut index) } {
            Ok(handle) => {
                log::debug!("Capture thread has raised priority");
                Raised(Some(handle))
            }
            Err(err) => {
                log::warn!("Capture thread keeps normal priority: {err}");
                Raised(None)
            }
        }
    }

    pub fn audio() -> Raised {
        raise(w!("Audio"))
    }

    pub fn video() -> Raised {
        raise(w!("Capture"))
    }

    impl Drop for Raised {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                // SAFETY: `handle` came from `AvSetMmThreadCharacteristicsW` on this thread: it is
                // not `Send`, so it cannot have moved.
                let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub struct Raised;

    pub fn video() -> Raised {
        Raised
    }
}

#[cfg(windows)]
pub use imp::audio;
pub use imp::video;
