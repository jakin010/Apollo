/// How much work sharing saved, for logging and measurement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShareStats {
    /// ffmpeg probe passes run (keyframes, scene detection).
    pub probes_run: u64,
    /// Probe results served without running one.
    pub probes_shared: u64,
    /// Frames decoded.
    pub frames_decoded: u64,
    /// Frames served without decoding them again.
    pub frames_shared: u64,
}
