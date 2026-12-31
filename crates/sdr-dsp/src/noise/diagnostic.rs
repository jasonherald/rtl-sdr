/// Snapshot of [`super::PowerSquelch`] internals for diagnostic logging
/// by higher-level crates that already depend on `tracing`.
/// Never correlated with audio content — just gate state.
#[derive(Debug, Clone, Copy)]
pub struct PowerSquelchDiagnostic {
    pub auto_squelch: bool,
    pub open: bool,
    pub noise_floor_db: f32,
    pub settle_count: u32,
    pub level_db: f32,
    pub last_measured_db: f32,
    /// Minus infinity while auto-squelch settles, when every block passes.
    pub last_threshold_db: f32,
}
