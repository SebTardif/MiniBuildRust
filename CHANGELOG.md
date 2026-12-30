# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.4.0](https://github.com/SebTardif/MiniBuildRust/compare/v0.3.2...v0.4.0) (2026-12-30)


### Features

* add --list and lock dry-run JSON through execute ([#31](https://github.com/SebTardif/MiniBuildRust/issues/31)) ([05815f0](https://github.com/SebTardif/MiniBuildRust/commit/05815f02c431850c94b5f0cf3f4d84446b05bbd5))

## [0.3.2](https://github.com/SebTardif/MiniBuildRust/compare/v0.3.1...v0.3.2) (2026-12-02)


### Bug Fixes

* stop silent wrong builds and a red nightly reporter ([#21](https://github.com/SebTardif/MiniBuildRust/issues/21)) ([4a4a37f](https://github.com/SebTardif/MiniBuildRust/commit/4a4a37f4cbd2a7257bcde3417512a30068557982))

## [0.3.1](https://github.com/SebTardif/MiniBuildRust/compare/v0.3.0...v0.3.1) (2026-11-09)


### Bug Fixes

* export env, keep output, and fail a bad cache clean ([#16](https://github.com/SebTardif/MiniBuildRust/issues/16)) ([7d8e95a](https://github.com/SebTardif/MiniBuildRust/commit/7d8e95a2e4816c2b69a38d87d3458fe9d6e5f8a0))

## [0.3.0](https://github.com/SebTardif/MiniBuildRust/compare/v0.2.0...v0.3.0) (2026-09-09)


### Features

* Buildfile include, JSON dry-run, and cache honesty ([#7](https://github.com/SebTardif/MiniBuildRust/issues/7)) ([7fa982d](https://github.com/SebTardif/MiniBuildRust/commit/7fa982dde6ffd487dce9c1b8d8509d00a5b104b1))

## [Unreleased]

### Added

* Did-you-mean suggestions for unknown flags, directives, and targets
* `include <path>` loads another Buildfile relative to the including file
* `--json` with `--dry-run` writes the plan as a JSON array to stdout
* Every run prints `jobs: N` to stderr

### Changed

* `--help` and `--version` print to stdout and exit 0
* `--help` wording matches the README CLI table
* `--dry-run` reports up-to-date skips instead of staying silent

### Fixed

* `--clean` without a TARGET rebuilds the default target
* Missing cache input and output paths are treated as stale
* Include errors report the include site and path

## [0.2.0](https://github.com/SebTardif/MiniBuildRust/compare/v0.1.0...v0.2.0) (2026-04-29)


### Features

* add --version flag and fix project quality issues ([67b0d11](https://github.com/SebTardif/MiniBuildRust/commit/67b0d11f0c25e59c93462c2d29dc97c0a57c7134))

## 0.1.0 (2026-04-29)


### Features

* add CI/CD pipeline with auto-versioning, security audits, and cross-platform releases ([dcfb024](https://github.com/SebTardif/MiniBuildRust/commit/dcfb024cad054c54416c823e4c55d3e8492a3c5c))


### Bug Fixes

* remove deprecated unlicensed/copyleft keys from deny.toml ([bb83619](https://github.com/SebTardif/MiniBuildRust/commit/bb83619a4759c42b98333346057fb91992440763))
* resolve all CI/CD pipeline failures ([ee68970](https://github.com/SebTardif/MiniBuildRust/commit/ee68970a08b48539f0d086bd954afdd5b4466399))
* use toolchain input for MSRV check to prevent dependabot version conflicts ([8cf58ae](https://github.com/SebTardif/MiniBuildRust/commit/8cf58ae60f2a79f6181c44f55a1c420b4c2a8174))
