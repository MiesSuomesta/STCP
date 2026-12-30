pub use crate::frame::{FLAG_COMPRESSED, FLAG_COMPRESSION_CAPABLE};
pub const DEFAULT_COMPRESSION_THRESHOLD: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionMode {
    Off,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CompressionLevel {
    VeryFast = 1,
    Fast = 2,
    Default = 3,
    High = 4,
    VeryHigh = 5,
}

impl CompressionLevel {
    pub fn from_u32(level: u32) -> Option<Self> {
        match level {
            1 => Some(Self::VeryFast),
            2 => Some(Self::Fast),
            3 => Some(Self::Default),
            4 => Some(Self::High),
            5 => Some(Self::VeryHigh),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CompressionConfig {
    pub mode: CompressionMode,
    pub threshold: usize,
    pub level: CompressionLevel,
}

impl Default for CompressionConfig {
    fn default() -> Self {
        Self {
            mode: CompressionMode::Off,
            threshold: DEFAULT_COMPRESSION_THRESHOLD,
            level: CompressionLevel::Default,
        }
    }
}

impl CompressionConfig {
    #[inline]
    pub fn should_try(self, len: usize) -> bool {
        self.mode == CompressionMode::Auto && len >= self.threshold
    }
}

