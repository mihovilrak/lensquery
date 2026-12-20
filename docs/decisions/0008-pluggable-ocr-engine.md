# 0008 - OCR backends implement one three-state engine trait

- **Status:** Accepted
- **Date:** 2026-09-25
- **Supersedes:** none

## Context

Image decoding, preprocessing, indexing, and Tesseract recognition were one
pipeline. Adding a platform-native or model-backed recognizer would either
duplicate that pipeline or spread backend switches through the indexer.

The boundary has two traps. An OCR result has three states (`Text`, `Empty`,
`Failed`), and not every engine reports per-word confidence. A generic string
result would collapse the first distinction. A bare `min_conf` argument would
invite an engine without confidence data to ignore a user-visible setting.

## Decision

Backends implement `ocr::Engine`. They receive preprocessed grayscale pixels,
language and layout intent, and return the existing `Ocr` enum. The trait also
reports availability and `ConfidenceSupport`, and has a per-thread `shutdown`
hook because expensive recognizer handles belong to worker threads.

The indexer stores a `&dyn Engine` in `IndexOptions`. It does not switch on a
backend name. The CLI/config layer resolves names through `ocr::engine` once,
before workers start. Unknown and unavailable engines fail instead of falling
back silently. A positive `--min-conf` is rejected for a backend that reports
`ConfidenceSupport::Unavailable`.

Tesseract is the only v0.1.0 implementation and remains the `auto` choice on
every platform. The old `dll` spelling remains an alias for existing config
files, while `tesseract` is the public name.

## Consequences

- Decoding, resizing, grayscale conversion, thorough-mode merging, and the
  three-state contract have one implementation for every backend.
- A new backend is one trait implementation, one registry entry, a feature
  gate when it brings dependencies, and a call to the shared conformance gate.
- Engines without word confidence remain usable with `--min-conf 0`, but can
  never pretend that the configured threshold was applied.
- The trait is synchronous. A backend whose native API is asynchronous adapts
  at its boundary. The worker pool and transaction model do not change.

## Reconsider when

- A backend needs colour pixels or backend-specific preprocessing that the
  grayscale contract cannot express.
- Per-worker construction cannot be represented by thread-local state and the
  zero-sized shared descriptor pattern.
- An engine needs structured failure reasons in the failed-image log rather
  than the current generic engine-failure reason.
