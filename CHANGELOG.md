# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [4.4.0](https://github.com/jdx/clx/compare/v4.3.0...v4.4.0) - 2027-01-02

### Added

- Let Rust hosts explain their own runs ([#221](https://github.com/jdx/clx/pull/221))

## [4.3.0](https://github.com/jdx/clx/compare/v4.2.0...v4.3.0) - 2027-01-02

### Added

- Explain slow runs and support interactive and Windows workers ([#218](https://github.com/jdx/clx/pull/218))

## [4.2.0](https://github.com/jdx/clx/compare/v4.1.0...v4.2.0) - 2027-01-01

### Added

- watch, replay and compare nested command runs ([#211](https://github.com/jdx/clx/pull/211))
- Inspect failed activities and replay terminal sessions in the guide ([#210](https://github.com/jdx/clx/pull/210))

## [4.1.0](https://github.com/jdx/clx/compare/v4.0.0...v4.1.0) - 2027-01-01

### Added

- Surface stalled transfers and inspect live runs ([#208](https://github.com/jdx/clx/pull/208))

## [4.0.0](https://github.com/jdx/clx/compare/v3.0.7...v4.0.0) - 2026-12-31

### Before you upgrade

- **Breaking:** Ship clx 4 with a shared terminal host and CLI ([#206](https://github.com/jdx/clx/pull/206))

## [3.0.7](https://github.com/jdx/clx/compare/v3.0.6...v3.0.7) - 2026-12-16

### Fixed

- *(progress)* keep scrollback when the terminal is resized ([#180](https://github.com/jdx/clx/pull/180))

## [3.0.6](https://github.com/jdx/clx/compare/v3.0.5...v3.0.6) - 2026-11-30

### Fixed

- *(deps)* update rust crate nix to 0.32 ([#170](https://github.com/jdx/clx/pull/170))

### Other

- *(deps)* lock file maintenance ([#172](https://github.com/jdx/clx/pull/172))
- fix beta clippy lints ([#171](https://github.com/jdx/clx/pull/171))
- *(deps)* lock file maintenance ([#167](https://github.com/jdx/clx/pull/167))
- *(deps)* lock file maintenance ([#161](https://github.com/jdx/clx/pull/161))
- *(deps)* lock file maintenance ([#157](https://github.com/jdx/clx/pull/157))
- *(deps)* update rust crate vt100 to 0.18.0 ([#154](https://github.com/jdx/clx/pull/154))

## [3.0.5](https://github.com/jdx/clx/compare/v3.0.4...v3.0.5) - 2026-10-23

### Fixed

- *(osc)* skip tmux passthrough when a nested terminal is the immediate terminal ([#147](https://github.com/jdx/clx/pull/147))

## [3.0.4](https://github.com/jdx/clx/compare/v3.0.3...v3.0.4) - 2026-10-06

### Fixed

- *(osc)* support tmux passthrough ([#133](https://github.com/jdx/clx/pull/133))

## [3.0.3](https://github.com/jdx/clx/compare/v3.0.2...v3.0.3) - 2026-09-29

### Fixed

- *(progress)* show running progress that reaches the terminal height without filling tmux scrollback ([#127](https://github.com/jdx/clx/pull/127))
- *(progress)* stop duplicating a final frame taller than the terminal ([#126](https://github.com/jdx/clx/pull/126))

## [3.0.2](https://github.com/jdx/clx/compare/v3.0.1...v3.0.2) - 2026-07-27

### Fixed

- *(progress)* don't write cursor escapes in text or quiet mode ([#113](https://github.com/jdx/clx/pull/113))

## [3.0.1](https://github.com/jdx/clx/compare/v3.0.0...v3.0.1) - 2026-07-27

### Fixed

- *(progress)* clear reflowed frame after resize ([#110](https://github.com/jdx/clx/pull/110))

## [3.0.0](https://github.com/jdx/clx/compare/v2.1.1...v3.0.0) - 2026-07-24

### Fixed

- *(deps)* [**breaking**] update rust crate tera to v2 ([#106](https://github.com/jdx/clx/pull/106))

## [2.1.1](https://github.com/jdx/clx/compare/v2.1.0...v2.1.1) - 2026-07-24

### Fixed

- *(progress)* wrap in-place redraws in synchronized updates ([#101](https://github.com/jdx/clx/pull/101))
- *(progress)* prevent frame duplication in println() ([#96](https://github.com/jdx/clx/pull/96))

### Other

- *(deps)* lock file maintenance ([#91](https://github.com/jdx/clx/pull/91))
- raise MSRV to Rust 1.88 ([#99](https://github.com/jdx/clx/pull/99))

## [2.1.0](https://github.com/jdx/clx/compare/v2.0.3...v2.1.0) - 2026-05-11

### Added

- *(progress)* add clear_jobs() to remove all top-level jobs ([#94](https://github.com/jdx/clx/pull/94))

## [2.0.3](https://github.com/jdx/clx/compare/v2.0.2...v2.0.3) - 2026-05-10

### Fixed

- *(progress)* update Tera template when body changes ([#92](https://github.com/jdx/clx/pull/92))

## [2.0.2](https://github.com/jdx/clx/compare/v2.0.1...v2.0.2) - 2026-05-03

### Other

- set dev profile debug to 1 ([#89](https://github.com/jdx/clx/pull/89))

## [2.0.1](https://github.com/jdx/clx/compare/v2.0.0...v2.0.1) - 2026-04-30

### Fixed

- *(progress)* suppress UI escape codes and duplicate lines in text mode ([#86](https://github.com/jdx/clx/pull/86))

## [2.0.0](https://github.com/jdx/clx/compare/v1.3.0...v2.0.0) - 2026-04-16

### Added

- *(progress)* add ProgressOutput::Quiet variant to suppress all progress output ([#80](https://github.com/jdx/clx/pull/80))

### Fixed

- *(deps)* update rust crate strum to 0.28 ([#70](https://github.com/jdx/clx/pull/70))

### Other

- *(deps)* lock file maintenance ([#83](https://github.com/jdx/clx/pull/83))
- *(deps)* lock file maintenance ([#82](https://github.com/jdx/clx/pull/82))
- *(deps)* lock file maintenance ([#81](https://github.com/jdx/clx/pull/81))
- *(deps)* lock file maintenance ([#76](https://github.com/jdx/clx/pull/76))
- *(deps)* lock file maintenance ([#73](https://github.com/jdx/clx/pull/73))
- *(deps)* lock file maintenance ([#72](https://github.com/jdx/clx/pull/72))

## [1.3.0](https://github.com/jdx/clx/compare/v1.2.0...v1.3.0) - 2026-01-31

### Added

- *(progress)* add multi-operation progress tracking ([#64](https://github.com/jdx/clx/pull/64))

## [1.2.0](https://github.com/jdx/clx/compare/v1.1.0...v1.2.0) - 2026-01-31

### Added

- add log crate integration for progress-aware logging ([#59](https://github.com/jdx/clx/pull/59))
- add SIGWINCH handling for terminal resize ([#57](https://github.com/jdx/clx/pull/57))
- add template functions and job query API ([#54](https://github.com/jdx/clx/pull/54))
- add environment variable controls for progress display ([#56](https://github.com/jdx/clx/pull/56))
- add convenience methods and ETA smoothing ([#55](https://github.com/jdx/clx/pull/55))
- *(progress)* add bytes() template function ([#49](https://github.com/jdx/clx/pull/49))

### Fixed

- *(ci)* remove rust-toolchain from release-plz workflow

### Other

- split progress.rs into modular directory structure ([#63](https://github.com/jdx/clx/pull/63))
- add unit tests for ETA/rate smoothing calculation ([#60](https://github.com/jdx/clx/pull/60))
- deduplicate refresh() and refresh_once() ([#62](https://github.com/jdx/clx/pull/62))
- add unit tests for error module ([#61](https://github.com/jdx/clx/pull/61))
- add unit tests for template functions ([#58](https://github.com/jdx/clx/pull/58))
- add comprehensive API documentation ([#51](https://github.com/jdx/clx/pull/51))
- document threading model for progress module ([#53](https://github.com/jdx/clx/pull/53))
- *(deps)* remove unused dependencies ([#50](https://github.com/jdx/clx/pull/50))

## [1.1.0](https://github.com/jdx/clx/compare/v1.0.0...v1.1.0) - 2026-01-31

### Added

- *(progress)* add hide_complete option to eta() and progress_bar() ([#47](https://github.com/jdx/clx/pull/47))
