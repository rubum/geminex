# Gemini Smart Adapter Guide

This guide explains how to set up and use the Gemini Smart Adapter for Codex. This adapter allows you to use Google's Gemini models while maintaining compatibility with Codex's internal "Responses API" and bypassing strict free-tier rate limits.

## Overview

The Gemini Smart Adapter is a protocol-aware proxy that sits between Codex and the Gemini API. It provides:
1. **Protocol Translation**: Converts Codex Responses API calls to Chat Completions.
2. **Context Preservation**: Caches `thought_signature` tokens required by Gemini 3.0 models for multi-turn tool calling.
3. **High Availability**: Automatically rotates through multiple API keys to mitigate `429 Too Many Requests` errors.

## Quick Start

### 1. Configure Codex
Update your `~/.codex/config.toml` to route requests through the local proxy:

```toml
[model_providers.gemini]
name = "Gemini Proxy"
base_url = "http://localhost:3030/v1"
wire_api = "responses"
requires_openai_auth = false

model_provider = "gemini"
model = "gemini-3-flash-preview"
```

### 2. Setup API Keys
Create or update the `.env` file in your `codex-rs` directory with one or more Gemini API keys:

```sh
# Single key
GEMINI_API_KEYS="your_key_here"

# Multiple keys for failover (recommended)
GEMINI_API_KEYS="key_1,key_2,key_3"
```

### 3. Launch the Proxy
Use the provided automation script to build and launch the proxy in a new terminal tab:

```bash
sh ./scripts/gemini-proxy.sh
```

## Advanced Configuration

### How Rate Limit Failover Works
The proxy maintains a thread-safe `KeyPool`. If the upstream Gemini API returns a `429 Too Many Requests` error, the proxy:
1. Intercepts the error.
2. Selects the next key from the pool.
3. Retries the request body automatically.

This happens invisibly to the Codex TUI, ensuring your coding flow is never interrupted by "Exceeded Retry Limit" hangs.

### Reasoning States (`thought_signature`)
Gemini 3.0 requires an opaque `thought_signature` to link model reasoning to tool outputs. The proxy automatically manages these signatures by caching them in memory indexed by `call_id`. You do not need to perform any manual tracking.

## Troubleshooting

- **400 Bad Request**: Typically means a `thought_signature` is missing or invalid. Ensure you are running the proxy with the `--gemini-bridge` flag (handled automatically by `gemini-proxy.sh`).
- **Proxy not connecting**: Ensure the `base_url` in your `config.toml` matches the port the proxy is listening on (default: `3030`).
- **Memory Security**: The proxy uses `mlock(2)` to lock API keys into physical RAM. This precludes them from being swapped to disk, but requires the process to have appropriate permissions on some Linux distributions.
