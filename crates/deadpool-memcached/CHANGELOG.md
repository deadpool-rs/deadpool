# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

<!-- next-header -->

## [Unreleased]

## [0.6.0] - 2026-12-02

- Update `async-memcached` dependency to version `0.11`

## [0.5.0] - 2026-08-26

- Update `async-memcached` dependency to version `0.7`
- Bump up MSRV to `1.85` and Rust edition to `2024`
- Add `Runtime` parameter to `Config::create_pool` so pool timeouts
  (`wait`, `create`, `recycle`) configured via `PoolConfig::timeouts` are
  honored. **Breaking:** `Config::create_pool` now takes
  `Option<Runtime>`.
- Update `deadpool` dependency to version `0.13.1`

## [0.4.0] - 2025-09-02

- Update `async-memcached` dependency to version `0.5`
- Bump up MSRV to `1.82`
- Re-export `async-memcached` features:
    - `polonius`
    - `udp`

## [0.3.2] - 2024-05-04

- Update `deadpool` dependency to version `0.12`
- Add `LICENSE-APACHE` and `LICENSE-MIT` files to published crates

## [0.3.1] - 2024-04-06

- Remove unused `futures` and `log` dependencies

## [0.3.0] - 2024-04-01

- Update `deadpool` dependency to version `0.11`
- Remove `async_trait` dependency
- Bump up MSRV to `1.75`

## [0.2.0] - 2023-09-25

- Update `deadpool` dependency to version `0.10`
- Bump up MSRV to `1.63` to match the one of `tokio`

## [0.1.2] - 2020-09-13

- Small documentation fixes and relaxed dependency version constraints.

## [0.1.0] - 2020-08-13

- Initial release.

<!-- next-url -->
[Unreleased]: https://github.com/deadpool-rs/deadpool/compare/deadpool-memcached-v0.6.0...HEAD
[0.6.0]: https://github.com/deadpool-rs/deadpool/compare/deadpool-memcached-v0.5.0...deadpool-memcached-v0.6.0
[0.5.0]: https://github.com/deadpool-rs/deadpool/compare/deadpool-memcached-v0.4.0...deadpool-memcached-v0.5.0
[0.4.0]: https://github.com/deadpool-rs/deadpool/compare/deadpool-memcached-v0.3.2...deadpool-memcached-v0.4.0
[0.3.2]: https://github.com/deadpool-rs/deadpool/compare/deadpool-memcached-v0.3.1...deadpool-memcached-v0.3.2
[0.3.1]: https://github.com/deadpool-rs/deadpool/compare/deadpool-memcached-v0.3.0...deadpool-memcached-v0.3.1
[0.3.0]: https://github.com/deadpool-rs/deadpool/compare/deadpool-memcached-v0.2.0...deadpool-memcached-v0.3.0
[0.2.0]: https://github.com/deadpool-rs/deadpool/compare/deadpool-memcached-v0.1.2...deadpool-memcached-v0.2.0
[0.1.2]: https://github.com/deadpool-rs/deadpool/compare/deadpool-memcached-v0.1.0...deadpool-memcached-v0.1.2
[0.1.0]: https://github.com/deadpool-rs/deadpool/deadpool-memcached-v0.1.0
