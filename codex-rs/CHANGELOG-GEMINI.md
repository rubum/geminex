# Changelog - Gemini Integration

All notable changes to the Gemini API integration and smart proxy.

## [2026-04-16]

### Added
- **Smart Responses Proxy (`codex-responses-api-proxy`)**:
  - Introduced `--gemini-bridge` mode to facilitate translation between the Codex Responses API and Gemini's OpenAI-compatible Chat Completions endpoint.
  - Implemented `GeminiSseAdapter` for real-time streaming translation of text chunks and tool calls.
- **Thought Signature Persistence**:
  - Added an in-memory `thought_signature` cache.
  - Proxy now extracts reasoning tokens from Gemini's response and re-injects them into subsequent function-calling turns, preventing `400 Bad Request` errors due to missing context.
- **Multi-Key Failover System**:
  - Support for `GEMINI_API_KEYS` (comma-separated list) via environment variables.
  - Implementation of a global `KeyPool` with a thread-safe `RwLock` round-robin/failover mechanism.
  - Automatic, invisible retry logic for `429 Too Many Requests` status codes.
- **Secure Memory Management**:
  - Enhanced API key ingestion to split multiple keys and protect each individually using `mlock(2)`.
  - Manual stack zeroization after key ingestion to prevent credential leaks.
- **Automation and Tooling**:
  - Created `scripts/gemini-proxy.sh` to automate proxy launching with environment loading and iTerm2 integration.
  - Added helpful status messages and TUI configuration reminders to the launcher output.

### Changed
- Refactored `read_api_key.rs` to support dynamic allocation and locking of multiple authorization headers.
- Updated `lib.rs` architecture to support a persistent key pool shared across worker threads.
- Enhanced proxy logging (`eprintln!`) to show active key rotation events.

### Fixed
- Resolved validation errors where Gemini expected a `thought_signature` for stateful reasoning.
- Fixed 400 errors related to missing `name` fields in tool output items.
- Corrected SSE event sequencing to ensure `response.output_item.added` is always emitted before text deltas.
