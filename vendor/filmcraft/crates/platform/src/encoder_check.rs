//! Answers about the hardware encoders that another process found.
//!
//! Asking NVENC, AMF or Quick Sync what they can encode loads the vendor's driver and opens an
//! encoder session. A driver that faults there takes the whole process with it, and nothing in this
//! process can catch that. A host that must survive it runs every [`Check::ask`] in a child process,
//! calls [`answers_come_from_elsewhere`] before [`crate::register`], and passes on what worked with
//! [`report_working`]. Until an answer is in, and for a check that took the child down, the encoder
//! counts as missing.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use filmcraft_export::Format;

/// One question for one vendor's encoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    NvencH264,
    NvencHevc,
    NvencHevcHdr,
    NvencAv1,
    NvencAv1Hdr,
    AmfH264,
    AmfHevc,
    AmfHevcHdr,
    QsvH264,
    QsvHevc,
    QsvHevcHdr,
    QsvAv1,
    QsvAv1Hdr,
}

static ELSEWHERE: AtomicBool = AtomicBool::new(false);
/// One bit per [`Check`] that worked.
static WORKING: AtomicU32 = AtomicU32::new(0);

impl Check {
    pub const ALL: [Check; 13] = [
        Check::NvencH264,
        Check::NvencHevc,
        Check::NvencHevcHdr,
        Check::NvencAv1,
        Check::NvencAv1Hdr,
        Check::AmfH264,
        Check::AmfHevc,
        Check::AmfHevcHdr,
        Check::QsvH264,
        Check::QsvHevc,
        Check::QsvHevcHdr,
        Check::QsvAv1,
        Check::QsvAv1Hdr,
    ];

    /// The name a child process is given and answers with.
    pub fn name(self) -> &'static str {
        match self {
            Check::NvencH264 => "nvenc-h264",
            Check::NvencHevc => "nvenc-hevc",
            Check::NvencHevcHdr => "nvenc-hevc-hdr",
            Check::NvencAv1 => "nvenc-av1",
            Check::NvencAv1Hdr => "nvenc-av1-hdr",
            Check::AmfH264 => "amf-h264",
            Check::AmfHevc => "amf-hevc",
            Check::AmfHevcHdr => "amf-hevc-hdr",
            Check::QsvH264 => "qsv-h264",
            Check::QsvHevc => "qsv-hevc",
            Check::QsvHevcHdr => "qsv-hevc-hdr",
            Check::QsvAv1 => "qsv-av1",
            Check::QsvAv1Hdr => "qsv-av1-hdr",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == name)
    }

    /// Ask the driver, in this process.
    pub fn ask(self) -> bool {
        #[cfg(target_os = "windows")]
        return match self {
            Check::NvencH264 => crate::nvenc::available(),
            Check::NvencHevc => crate::nvenc::hevc_available(),
            Check::NvencHevcHdr => crate::nvenc::hevc_hdr_available(),
            Check::NvencAv1 => crate::nvenc::av1_available(),
            Check::NvencAv1Hdr => crate::nvenc::av1_hdr_available(),
            Check::AmfH264 => crate::amf::h264_available(),
            Check::AmfHevc => crate::amf::hevc_available(),
            Check::AmfHevcHdr => crate::amf::hevc_hdr_available(),
            Check::QsvH264 => crate::qsv::h264_available(),
            Check::QsvHevc => crate::qsv::hevc_available(),
            Check::QsvHevcHdr => crate::qsv::hevc_hdr_available(),
            Check::QsvAv1 => crate::qsv::av1_available(),
            Check::QsvAv1Hdr => crate::qsv::av1_hdr_available(),
        };
        #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
        return match self {
            Check::NvencH264 => crate::nvenc::available(),
            Check::NvencHevc => crate::nvenc::hevc_available(),
            Check::NvencHevcHdr => crate::nvenc::hevc_hdr_available(),
            _ => false,
        };
        #[cfg(not(any(target_os = "windows", all(target_os = "linux", target_pointer_width = "64"))))]
        false
    }

    fn bit(self) -> u32 {
        1 << (self as u32)
    }
}

/// From now on no probe of this process loads an encoder driver: only [`report_working`] says what works.
pub fn answers_come_from_elsewhere() {
    ELSEWHERE.store(true, Ordering::Release);
}

/// `check` worked in the process that asked it.
pub fn report_working(check: Check) {
    WORKING.fetch_or(check.bit(), Ordering::AcqRel);
}

/// The answer from elsewhere, or `None` when this process asks its drivers itself.
pub(crate) fn known(check: Check) -> Option<bool> {
    ELSEWHERE.load(Ordering::Acquire).then(|| WORKING.load(Ordering::Acquire) & check.bit() != 0)
}

/// Whether an export of `format` must leave this encoder alone. `checks` are the vendor's own for
/// H.264, H.265 and AV1.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn ruled_out(format: Format, [h264, hevc, av1]: [Option<Check>; 3]) -> bool {
    let check = match format {
        Format::H264 => h264,
        Format::Hevc => hevc,
        Format::Av1 => av1,
        _ => None,
    };
    check.and_then(known) == Some(false)
}
