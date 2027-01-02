# Changelog

## [Unreleased]

### Added

- The app always keeps a log file of limited size, so a fault can be
  [traced afterwards](docs/guides/troubleshooting-logs.md). **Detailed log**
  in the General panel adds levels, squelch and each step of a scan.
- Linux users can [override satellite tuning](docs/guides/satellite-tuning.md)
  by NORAD number. The Satellites panel flags active overrides for
  manual tuning, scheduled passes and Doppler tracking.
