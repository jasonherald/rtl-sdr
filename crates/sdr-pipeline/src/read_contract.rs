//! Shared hardware-free checks for the live IQ adapters.
use crate::source_manager::{ReadOutcome, Source};
use sdr_types::{Complex, SourceError};
use std::time::{Duration, Instant};

const BUDGET: Duration = Duration::from_millis(30);
// Allow for socket timeout rounding and CI scheduling.
const TOLERANCE: Duration = Duration::from_millis(250);

pub fn idle_read_waits(source: &mut dyn Source) {
    let start = Instant::now();
    let result = source.read_samples(&mut [Complex::default()], BUDGET);
    let elapsed = start.elapsed();
    assert!(matches!(result, Ok(ReadOutcome::Idle)), "{result:?}");
    assert!(
        (BUDGET..BUDGET + TOLERANCE).contains(&elapsed),
        "{elapsed:?}"
    );
}

/// Release one pair or terminate the producer while a read is waiting.
/// A multi-pair destination catches readers that insist on filling it.
pub fn during_wait(
    source: &mut dyn Source,
    signal: impl FnOnce() + Send,
) -> Result<ReadOutcome, SourceError> {
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(BUDGET);
            signal();
        });
        let start = Instant::now();
        let result = source.read_samples(&mut [Complex::default(); 8], Duration::from_secs(2));
        let elapsed = start.elapsed();
        assert!(
            elapsed < BUDGET + TOLERANCE,
            "missed wakeup after {elapsed:?}"
        );
        result
    })
}
