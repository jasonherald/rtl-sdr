//! Nominal physical coverage for receiver planning. The E4000 gap varies
//! and some non-Blog R828D boards cut off near 1 GHz. A live tune must
//! still be acknowledged, even inside a band.
//! <https://www.rtl-sdr.com/about-rtl-sdr/>
use librtlsdr_rs::TunerType;
use std::ops::RangeInclusive;

pub(super) fn for_tuner(tuner: TunerType, blog_v4: bool) -> &'static [RangeInclusive<u32>] {
    const R82XX: RangeInclusive<u32> = 24_000_000..=1_766_000_000;
    const R828D_STANDARD: RangeInclusive<u32> = 24_000_000..=1_000_000_000;
    const FC0012: RangeInclusive<u32> = 22_000_000..=948_600_000;
    const FC0013: RangeInclusive<u32> = 22_000_000..=1_100_000_000;
    match tuner {
        TunerType::R820T => &[R82XX],
        TunerType::R828D if blog_v4 => &[R82XX],
        TunerType::R828D => &[R828D_STANDARD],
        TunerType::Fc0012 => &[FC0012],
        TunerType::Fc0013 => &[FC0013],
        TunerType::Fc2580 => &[146_000_000..=308_000_000, 438_000_000..=924_000_000],
        TunerType::E4000 => &[52_000_000..=1_099_999_999, 1_250_000_001..=2_200_000_000],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        DIRECT_SAMPLING_I, DIRECT_SAMPLING_OFF, DIRECT_SAMPLING_Q, RtlSdrSource, Source,
        SourceError, TunerType,
    };

    #[test]
    fn only_the_open_tuner_path_reports_physical_bands() -> Result<(), SourceError> {
        let mut source = RtlSdrSource::new(0);
        assert_eq!(source.tuner_bands(), []);
        source.simulated_tuner = Some((TunerType::R820T, false));
        for mode in [DIRECT_SAMPLING_I, DIRECT_SAMPLING_Q] {
            source.set_direct_sampling(mode)?;
            assert_eq!(source.tuner_bands(), []);
            source.set_direct_sampling(DIRECT_SAMPLING_OFF)?;
            assert!(
                source
                    .tuner_bands()
                    .iter()
                    .any(|b| b.contains(&146_000_000))
            );
        }
        source.simulated_tuner = None;
        assert_eq!(source.tuner_bands(), []);
        Ok(())
    }

    #[test]
    fn gaps_and_model_specific_limits_are_not_a_continuous_panel_range() {
        let mut source = RtlSdrSource::new(0);
        let mut covers = |model, v4, hz| {
            source.simulated_tuner = Some((model, v4));
            source.tuner_bands().iter().any(|b| b.contains(&hz))
        };
        assert!(covers(TunerType::Fc0012, false, 948_600_000));
        assert!(!covers(TunerType::Fc0012, false, 948_600_001));
        assert!(covers(TunerType::Fc0013, false, 1_000_000_000));
        assert!(!covers(TunerType::Fc0013, false, 1_100_000_001));
        assert!(covers(TunerType::Fc2580, false, 308_000_000));
        assert!(!covers(TunerType::Fc2580, false, 400_000_000));
        assert!(covers(TunerType::Fc2580, false, 438_000_000));
        assert!(covers(TunerType::E4000, false, 1_099_999_999));
        assert!(covers(TunerType::E4000, false, 1_250_000_001));
        assert!(!covers(TunerType::E4000, false, 1_200_000_000));
        assert!(covers(TunerType::R828D, true, 1_200_000_000));
        assert!(!covers(TunerType::R828D, false, 1_200_000_000));
        assert!(covers(TunerType::R820T, false, 1_700_000_000));
        assert!(!covers(TunerType::Unknown, false, 100_000_000));
    }
}
