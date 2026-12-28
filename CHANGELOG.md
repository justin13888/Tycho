# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.0-rc.2](https://github.com/justin13888/Tycho/releases/tag/v0.1.0-rc.2) - 2026-12-28

### Added

- *(collect)* allow a separate token per owner
- *(web)* [**breaking**] sign with Ed25519 instead of ES256
- *(collect)* allow turning traffic off
- *(deploy)* add container image and Kubernetes manifests
- *(web)* add charts, repository management and FAPI 2.0 sign-in
- *(collect)* record stars, metrics, releases and traffic daily
- *(store)* add crash-safe append-only text storage

### Other

- next is 0.1.0-rc.2
- *(release)* v0.1.0-rc.1 ([#2](https://github.com/justin13888/Tycho/pull/2))
- let release-plz tag releases
- *(release)* v0.1.0-rc.1 ([#1](https://github.com/justin13888/Tycho/pull/1))
- release through automated pull requests
- keep the kill test away from the lock tests
- publish images on tags and test the container
- add README with setup, permissions and restore
- pin the newest toolchain with a published image
- set up toolchain, hooks and CI

## [0.1.0-rc.1](https://github.com/justin13888/Tycho/releases/tag/v0.1.0-rc.1) - 2026-12-28

### Added

- *(web)* [**breaking**] sign with Ed25519 instead of ES256
- *(collect)* allow turning traffic off
- *(deploy)* add container image and Kubernetes manifests
- *(web)* add charts, repository management and FAPI 2.0 sign-in
- *(collect)* record stars, metrics, releases and traffic daily
- *(store)* add crash-safe append-only text storage

### Other

- let release-plz tag releases
- *(release)* v0.1.0-rc.1 ([#1](https://github.com/justin13888/Tycho/pull/1))
- release through automated pull requests
- keep the kill test away from the lock tests
- publish images on tags and test the container
- add README with setup, permissions and restore
- pin the newest toolchain with a published image
- set up toolchain, hooks and CI
