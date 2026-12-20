//! UTC transmission starts from NWS Worldwide Marine Radiofacsimile
//! Broadcast Schedules (7 March 2025), section III, verified against the
//! individual station sheets. Times indicate transmission, not forecast validity.
//! <https://www.weather.gov/media/marine/rfax.pdf>
//! The cyclone and ice slots vary seasonally. Names describe the scheduled slot.

use super::{DailyWindow, ScheduledProduct, WefaxChannel, WefaxStation};

const fn slot(hour: u16, minute: u16, name: &'static str) -> ScheduledProduct {
    assert!(hour < 24 && minute < 60);
    ScheduledProduct {
        start_min_utc: hour * 60 + minute,
        name,
    }
}

// The sheets list start times, including the final product. Allow one
// typical chart for the tail, without marking hours between sessions active.
const fn block(products: &'static [ScheduledProduct]) -> DailyWindow {
    const FINAL_CHART_MINUTES: u16 = 10;
    DailyWindow {
        start_min_utc: products[0].start_min_utc,
        end_min_utc: (products[products.len() - 1].start_min_utc + FINAL_CHART_MINUTES) % 1440,
        products,
    }
}

const fn channel(freq_hz: u64, windows: &'static [DailyWindow]) -> WefaxChannel {
    WefaxChannel { freq_hz, windows }
}

const NMG: &[DailyWindow] = &[NMG_0000, NMG_0600, NMG_1200, NMG_1800];
const NMF: &[DailyWindow] = &[NMF_0230, NMF_0745, NMF_1400, NMF_1720];
const NMC: &[DailyWindow] = &[NMC_0140, NMC_0655, NMC_1120, NMC_1400, NMC_1820, NMC_2320];
const NOJ: &[DailyWindow] = &[NOJ_0340, NOJ_0950, NOJ_1540, NOJ_2150];

// 22527 kHz joins Point Reyes partway through its 1820Z session.
// The first three starts (1820, 1822 and 1832) are on other channels.
const NMC_1840: DailyWindow = DailyWindow {
    start_min_utc: 18 * 60 + 40,
    products: NMC_1820.products.split_at(3).1,
    ..NMC_1820
};

/// Assigned RF frequencies. The WEFAX demodulator handles the USB offset.
pub static KNOWN_WEFAX_STATIONS: &[WefaxStation] = &[
    WefaxStation {
        name: "NMG New Orleans",
        lat_deg: 29.88,
        lon_deg: -89.94,
        channels: &[
            channel(4_317_900, NMG),
            channel(8_503_900, NMG),
            channel(12_789_900, NMG),
            channel(17_146_400, &[NMG_1200, NMG_1800]),
        ],
    },
    WefaxStation {
        name: "NMF Boston",
        lat_deg: 41.70,
        lon_deg: -70.52,
        channels: &[
            channel(4_235_000, &[NMF_0230, NMF_0745]),
            channel(6_340_500, NMF),
            channel(9_110_000, NMF),
            channel(12_750_000, &[NMF_1400, NMF_1720]),
        ],
    },
    WefaxStation {
        name: "NMC Point Reyes",
        lat_deg: 38.10,
        lon_deg: -122.87,
        channels: &[
            channel(4_346_000, &[NMC_0140, NMC_0655, NMC_1120, NMC_1400]),
            channel(8_682_000, NMC),
            channel(12_786_000, NMC),
            channel(17_151_200, NMC),
            channel(22_527_000, &[NMC_1840, NMC_2320]),
        ],
    },
    WefaxStation {
        name: "NOJ Kodiak",
        lat_deg: 57.65,
        lon_deg: -152.63,
        channels: &[
            channel(2_054_000, NOJ),
            channel(4_298_000, NOJ),
            channel(8_459_000, NOJ),
            channel(12_412_500, NOJ),
        ],
    },
];

// https://www.weather.gov/media/marine/hfmarsh.txt
const NMF_0230: DailyWindow = block(&[
    slot(2, 30, "Test pattern"),
    slot(2, 33, "Preliminary surface analysis"),
    slot(2, 43, "Broadcast schedule (part 1)"),
    slot(2, 54, "Broadcast schedule (part 2)"),
    slot(3, 5, "Request for comments"),
    slot(3, 15, "Wind and wave analysis"),
    slot(3, 25, "Surface analysis · NE Atlantic (part 1)"),
    slot(3, 38, "Surface analysis · NW Atlantic (part 2)"),
    slot(3, 51, "Satellite image"),
    slot(4, 2, "Surface analysis · NE Atlantic (part 1) (repeat)"),
    slot(4, 15, "Surface analysis · NW Atlantic (part 2) (repeat)"),
    slot(4, 28, "500 mb analysis"),
    slot(4, 38, "Ice chart (seasonal) (repeat)"),
    slot(4, 52, "Cyclone danger / high wind and waves"),
]);

const NMF_0745: DailyWindow = block(&[
    slot(7, 45, "Test pattern"),
    slot(7, 55, "Preliminary surface analysis"),
    slot(8, 5, "24h surface forecast"),
    slot(8, 15, "24h wind and wave forecast"),
    slot(8, 25, "24h 500 mb forecast"),
    slot(8, 35, "36h 500 mb forecast"),
    slot(8, 45, "48h surface forecast"),
    slot(8, 55, "48h wind and wave forecast"),
    slot(9, 5, "48h 500 mb forecast"),
    slot(9, 15, "48h wave period forecast"),
    slot(9, 25, "Surface analysis · NE Atlantic (part 1)"),
    slot(9, 38, "Surface analysis · NW Atlantic (part 2)"),
    slot(9, 51, "Satellite image"),
    slot(10, 2, "Surface analysis · NE Atlantic (part 1) (repeat)"),
    slot(10, 15, "Surface analysis · NW Atlantic (part 2) (repeat)"),
    slot(10, 28, "Cyclone danger / high wind and waves"),
    slot(10, 39, "Ice chart (seasonal) (repeat)"),
]);

const NMF_1400: DailyWindow = block(&[
    slot(14, 0, "Test pattern"),
    slot(14, 5, "Broadcast schedule (part 1)"),
    slot(14, 20, "Broadcast schedule (part 2)"),
    slot(14, 33, "Request for comments"),
    slot(14, 43, "Product bulletin"),
    slot(14, 53, "Preliminary surface analysis"),
    slot(15, 3, "Satellite image"),
    slot(15, 15, "Wind and wave analysis"),
    slot(15, 25, "Surface analysis · NE Atlantic (part 1)"),
    slot(15, 38, "Surface analysis · NW Atlantic (part 2)"),
    slot(16, 0, "Ice chart (seasonal) (repeat)"),
]);

const NMF_1720: DailyWindow = block(&[
    slot(17, 20, "Test pattern"),
    slot(17, 23, "Surface analysis · NE Atlantic (part 1) (repeat)"),
    slot(17, 36, "Surface analysis · NW Atlantic (part 2) (repeat)"),
    slot(17, 49, "500 mb analysis"),
    slot(17, 59, "Sea state analysis"),
    slot(18, 10, "24h surface forecast"),
    slot(18, 24, "Cyclone danger / high wind and waves"),
    slot(18, 35, "24h wind and wave forecast"),
    slot(18, 55, "24h 500 mb forecast"),
    slot(19, 5, "36h 500 mb forecast"),
    slot(19, 15, "96h surface forecast"),
    slot(19, 25, "96h wind and wave forecast"),
    slot(19, 35, "96h 500 mb forecast"),
    slot(19, 45, "96h wave period forecast"),
    slot(19, 55, "48h surface forecast"),
    slot(20, 5, "48h wind and wave forecast"),
    slot(20, 15, "48h 500 mb forecast"),
    slot(20, 25, "48h wave period forecast"),
    slot(20, 35, "Preliminary surface analysis"),
    slot(20, 45, "72h surface forecast"),
    slot(20, 55, "72h wind and wave forecast"),
    slot(21, 5, "72h 500 mb forecast"),
    slot(21, 15, "72h wave period forecast"),
    slot(21, 25, "Surface analysis · NE Atlantic (part 1)"),
    slot(21, 38, "Surface analysis · NW Atlantic (part 2)"),
    slot(21, 51, "Satellite image"),
    slot(22, 2, "Surface analysis · NE Atlantic (part 1) (repeat)"),
    slot(22, 15, "Surface analysis · NW Atlantic (part 2) (repeat)"),
    slot(22, 28, "Cyclone danger / high wind and waves"),
    slot(22, 39, "Ice chart (seasonal)"),
]);

// https://www.weather.gov/media/marine/hfgulf.txt
const NMG_0000: DailyWindow = block(&[
    slot(0, 0, "Test pattern"),
    slot(0, 5, "Surface analysis · west"),
    slot(0, 20, "Tropical surface analysis · east"),
    slot(0, 35, "24h wind and wave forecast (repeat)"),
    slot(0, 45, "48h wind and wave forecast (repeat)"),
    slot(0, 55, "72h wind and wave forecast (repeat)"),
    slot(1, 5, "24h surface forecast (repeat)"),
    slot(1, 15, "48h surface forecast (repeat)"),
    slot(1, 25, "72h surface forecast (repeat)"),
    slot(1, 35, "Cyclone danger / high wind and waves"),
    slot(1, 50, "72h wave period and swell forecast (repeat)"),
    slot(2, 0, "Tropical GOES infrared image"),
    slot(2, 15, "Sea state analysis"),
    slot(2, 25, "Request for comments"),
    slot(2, 45, "High seas forecast"),
]);

const NMG_0600: DailyWindow = block(&[
    slot(6, 0, "Test pattern"),
    slot(6, 5, "Surface analysis · west"),
    slot(6, 20, "Tropical surface analysis · east"),
    slot(6, 35, "48h wave period and swell forecast"),
    slot(6, 45, "Sea state analysis (repeat)"),
    slot(6, 55, "24h surface forecast"),
    slot(7, 5, "48h surface forecast"),
    slot(7, 15, "72h surface forecast"),
    slot(7, 25, "24h wind and wave forecast"),
    slot(7, 35, "Cyclone danger / high wind and waves"),
    slot(7, 50, "48h wind and wave forecast"),
    slot(8, 0, "Tropical GOES infrared image"),
    slot(8, 15, "72h wind and wave forecast"),
    slot(8, 25, "72h wave period and swell forecast"),
    slot(8, 35, "Sea state analysis (repeat)"),
    slot(8, 45, "High seas forecast"),
]);

const NMG_1200: DailyWindow = block(&[
    slot(12, 0, "Test pattern"),
    slot(12, 5, "Surface analysis · west"),
    slot(12, 20, "Tropical surface analysis · east"),
    slot(12, 35, "24h wind and wave forecast (repeat)"),
    slot(12, 45, "48h wind and wave forecast (repeat)"),
    slot(12, 55, "72h wind and wave forecast (repeat)"),
    slot(13, 5, "24h surface forecast (repeat)"),
    slot(13, 15, "48h surface forecast (repeat)"),
    slot(13, 25, "72h surface forecast (repeat)"),
    slot(13, 35, "Cyclone danger / high wind and waves"),
    slot(13, 50, "36h wind and wave forecast"),
    slot(14, 0, "Tropical GOES infrared image"),
    slot(14, 15, "Sea state analysis"),
    slot(14, 25, "Product bulletin"),
    slot(14, 45, "High seas forecast"),
]);

const NMG_1800: DailyWindow = block(&[
    slot(18, 0, "Test pattern"),
    slot(18, 5, "Surface analysis · west"),
    slot(18, 20, "Tropical surface analysis · east"),
    slot(18, 35, "48h wave period and swell forecast"),
    slot(18, 45, "Sea state analysis (repeat)"),
    slot(18, 55, "24h surface forecast"),
    slot(19, 5, "48h surface forecast"),
    slot(19, 15, "72h surface forecast"),
    slot(19, 25, "24h wind and wave forecast"),
    slot(19, 35, "Cyclone danger / high wind and waves"),
    slot(19, 50, "48h wind and wave forecast"),
    slot(20, 0, "Tropical GOES infrared image"),
    slot(20, 15, "72h wind and wave forecast"),
    slot(20, 25, "Broadcast schedule"),
    slot(20, 45, "High seas forecast"),
]);

// https://www.weather.gov/media/marine/hfreyes.txt
const NMC_0140: DailyWindow = block(&[
    slot(1, 40, "Test pattern"),
    slot(1, 43, "NE Pacific GOES infrared image"),
    slot(1, 54, "Pacific GOES infrared image"),
    slot(2, 5, "Tropical sea state analysis"),
    slot(2, 15, "Tropical 48h surface forecast"),
    slot(2, 25, "Tropical 48h wind and wave forecast"),
    slot(2, 35, "Tropical 72h wind and wave forecast"),
    slot(2, 45, "500 mb analysis"),
    slot(2, 55, "Sea state and wind waves"),
    slot(3, 5, "Preliminary surface · NE Pacific (part 1)"),
    slot(3, 18, "Preliminary surface · NW Pacific (part 2)"),
    slot(3, 31, "Surface analysis · NE Pacific (part 1)"),
    slot(3, 44, "Surface analysis · NW Pacific (part 2)"),
    slot(3, 57, "Cyclone danger / high wind and waves"),
    slot(4, 8, "Tropical surface analysis"),
]);

const NMC_0655: DailyWindow = block(&[
    slot(6, 55, "Test pattern"),
    slot(6, 57, "96h 500 mb forecast (repeat)"),
    slot(7, 7, "96h surface forecast (repeat)"),
    slot(7, 17, "96h wind and wave forecast (repeat)"),
    slot(7, 27, "96h wave period forecast (repeat)"),
    slot(7, 37, "Tropical GOES infrared image"),
    slot(7, 48, "Wind and wave analysis"),
    slot(7, 58, "24h surface forecast"),
    slot(8, 8, "24h wind and wave forecast"),
    slot(8, 18, "24h 500 mb forecast"),
    slot(8, 28, "48h surface forecast"),
    slot(8, 38, "48h wind and wave forecast"),
    slot(8, 48, "48h 500 mb forecast"),
    slot(8, 58, "48h wave period and swell forecast"),
    slot(9, 8, "Pacific GOES infrared image"),
    slot(9, 19, "Surface analysis · NE Pacific (part 1)"),
    slot(9, 32, "Surface analysis · NW Pacific (part 2)"),
    slot(9, 45, "Tropical surface analysis"),
    slot(9, 59, "Tropical 24h wind and wave forecast"),
    slot(10, 9, "Cyclone danger / high wind and waves"),
]);

const NMC_1120: DailyWindow = block(&[
    slot(11, 20, "Test pattern"),
    slot(11, 24, "Broadcast schedule (part 1)"),
    slot(11, 35, "Broadcast schedule (part 2)"),
    slot(11, 46, "Request for comments"),
    slot(11, 57, "Product bulletin"),
    slot(12, 8, "Tropical 48h wind and wave forecast"),
    slot(12, 18, "Tropical 72h wind and wave forecast"),
    slot(12, 28, "Tropical 48h wave period and swell"),
]);

const NMC_1400: DailyWindow = block(&[
    slot(14, 0, "Test pattern"),
    slot(14, 3, "NE Pacific GOES infrared image"),
    slot(14, 14, "Pacific GOES infrared image"),
    slot(14, 25, "Tropical sea state analysis"),
    slot(14, 35, "Tropical 48h surface forecast"),
    slot(14, 45, "500 mb analysis"),
    slot(14, 55, "Sea state and wind waves"),
    slot(15, 5, "Preliminary surface · NE Pacific (part 1)"),
    slot(15, 18, "Preliminary surface · NW Pacific (part 2)"),
    slot(15, 31, "Surface analysis · NE Pacific (part 1)"),
    slot(15, 44, "Surface analysis · NW Pacific (part 2)"),
    slot(15, 57, "Cyclone danger / high wind and waves"),
    slot(16, 8, "Tropical surface analysis"),
]);

const NMC_1820: DailyWindow = block(&[
    slot(18, 20, "Test pattern"),
    slot(18, 22, "24h surface forecast"),
    slot(18, 32, "24h wind and wave forecast"),
    slot(18, 42, "24h 500 mb forecast"),
    slot(18, 52, "Sea surface temperature · Pacific"),
    slot(19, 2, "Sea surface temperature · NE Pacific"),
    slot(19, 13, "Tropical GOES infrared image"),
    slot(19, 23, "Wind and wave analysis"),
    slot(19, 33, "96h surface forecast"),
    slot(19, 43, "96h wind and wave forecast"),
    slot(19, 53, "96h 500 mb forecast"),
    slot(20, 3, "96h wave period and swell forecast"),
    slot(20, 13, "48h surface forecast"),
    slot(20, 23, "48h wind and wave forecast"),
    slot(20, 33, "48h 500 mb forecast"),
    slot(20, 43, "48h wave period and swell forecast"),
    slot(20, 53, "72h surface forecast"),
    slot(21, 3, "72h wind and wave forecast"),
    slot(21, 13, "Pacific GOES infrared image"),
    slot(21, 24, "Surface analysis · NE Pacific (part 1)"),
    slot(21, 37, "Surface analysis · NW Pacific (part 2)"),
    slot(21, 50, "Tropical surface analysis"),
    slot(22, 4, "Tropical 24h wind and wave forecast"),
    slot(22, 14, "Cyclone danger / high wind and waves"),
]);

const NMC_2320: DailyWindow = block(&[
    slot(23, 20, "Test pattern"),
    slot(23, 24, "Broadcast schedule (part 1)"),
    slot(23, 35, "Broadcast schedule (part 2)"),
    slot(23, 46, "Tropical 48h wave period and swell"),
    slot(23, 56, "Tropical 72h wave period and swell"),
]);

// https://www.weather.gov/media/marine/hfak.txt
const NOJ_0340: DailyWindow = block(&[
    slot(3, 40, "Test pattern"),
    slot(3, 43, "Sea ice analysis"),
    slot(4, 3, "Surface analysis"),
    slot(4, 27, "24h surface forecast (repeat)"),
    slot(4, 37, "48h surface forecast (repeat)"),
    slot(4, 47, "96h surface forecast (repeat)"),
    slot(4, 56, "Sea state analysis"),
    slot(5, 6, "GOES infrared image"),
    slot(5, 17, "500 mb analysis"),
    slot(5, 27, "Symbols and abbreviations"),
    slot(5, 48, "Request for comments"),
    slot(5, 58, "24h 500 mb forecast"),
]);

const NOJ_0950: DailyWindow = block(&[
    slot(9, 50, "Test pattern"),
    slot(9, 53, "Surface analysis"),
    slot(10, 17, "24h surface forecast"),
    slot(10, 27, "24h wind and wave forecast"),
    slot(10, 37, "48h surface forecast"),
    slot(10, 47, "48h wind and wave forecast"),
    slot(10, 57, "5-day sea ice forecast"),
    slot(11, 17, "GOES infrared image"),
    slot(11, 28, "48h wave period and swell forecast"),
    slot(11, 38, "48h 500 mb forecast"),
    slot(11, 48, "Sea surface temperature"),
    slot(11, 59, "Cook Inlet ice forecast"),
]);

const NOJ_1540: DailyWindow = block(&[
    slot(15, 40, "Test pattern"),
    slot(15, 43, "5-day sea ice forecast (repeat)"),
    slot(16, 3, "Surface analysis"),
    slot(16, 27, "24h surface forecast (repeat)"),
    slot(16, 37, "48h surface forecast (repeat)"),
    slot(16, 47, "96h surface forecast (repeat)"),
    slot(16, 56, "Sea state analysis (repeat)"),
    slot(17, 6, "GOES infrared image"),
    slot(17, 17, "500 mb analysis"),
    slot(17, 27, "Broadcast schedule"),
    slot(17, 48, "Product bulletin"),
    slot(17, 58, "24h 500 mb forecast"),
    slot(18, 8, "48h 500 mb forecast"),
]);

const NOJ_2150: DailyWindow = block(&[
    slot(21, 50, "Test pattern"),
    slot(21, 53, "Surface analysis"),
    slot(22, 3, "24h surface forecast"),
    slot(22, 17, "24h wind and wave forecast"),
    slot(22, 27, "48h surface forecast"),
    slot(22, 37, "48h wind and wave forecast"),
    slot(22, 47, "48h wave period and swell forecast"),
    slot(22, 57, "Sea ice analysis (repeat)"),
    slot(23, 7, "GOES infrared image"),
    slot(23, 17, "72h surface forecast"),
    slot(23, 28, "72h wind and wave forecast"),
    slot(23, 38, "72h wave period and swell forecast"),
    slot(23, 48, "96h surface forecast"),
    slot(23, 58, "96h wind and wave forecast"),
    slot(0, 8, "96h wave period and swell forecast"),
    slot(0, 18, "96h 500 mb forecast"),
]);
