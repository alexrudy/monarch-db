# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.2](https://github.com/alexrudy/monarch-db/compare/v0.2.1...v0.2.2) - 2027-01-01

### Added

- take over from migrations counted in user_version

### Other

- install with cargo add and fix the migrate example ([#9](https://github.com/alexrudy/monarch-db/pull/9))

## [0.2.1](https://github.com/alexrudy/monarch-db/compare/v0.2.0...v0.2.1) - 2027-01-01

### Added

- let older builds use databases with compatible migrations
- back up databases before migrating them

### Other

- Merge pull request #7 from alexrudy/feature/backup-before-migrating

## [0.2.0](https://github.com/alexrudy/monarch-db/compare/v0.1.1...v0.2.0) - 2026-12-24

### Added

- [**breaking**] reject databases newer than known migrations

### Other

- Bump rusqlite from 0.41.1 to 0.44.0
- Only build on ubuntu
- Upgrade rusqlite again
- Configure cargo-audit
- Allow for CVE in SQLite
- Add dependabot configuration
- Upgrade dependencies

## [0.1.1](https://github.com/alexrudy/monarch-db/compare/v0.1.0...v0.1.1) - 2025-07-13

### Other

- Access to a direct migration manager
- Remove registry token and use trusted publisher
