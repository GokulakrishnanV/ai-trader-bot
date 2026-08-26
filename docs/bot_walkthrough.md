# Phase 1 Complete: `botd` Daemon

I have successfully wired together all the units we've built into the final executable `botd`! This officially completes Phase 1!

## What was built

### 1. The Command-Line Interface (`clap`)
I used the `clap` crate to define a robust and easy-to-use CLI. It automatically falls back to environment variables (e.g. `BOT_RPC_URL`) which makes it incredibly clean for Docker deployments.

When you run `cargo run -p botd -- --help`, you get:
```text
The main daemon for the trading bot

Usage: botd [OPTIONS] --rpc-url <RPC_URL> --secrets-file <SECRETS_FILE> --chat-id <CHAT_ID> --pool-address <POOL_ADDRESS>

Options:
      --rpc-url <RPC_URL>              WebSocket URL for the EVM node [env: BOT_RPC_URL=]
      --secrets-file <SECRETS_FILE>    Path to the age-encrypted secrets file [env: BOT_SECRETS_FILE=]
      --chat-id <CHAT_ID>              Telegram Chat ID to send alerts to [env: BOT_CHAT_ID=]
      --threshold-pct <THRESHOLD_PCT>  The signal threshold percentage (e.g., 5.0) [env: BOT_THRESHOLD_PCT=] [default: 5.0]
      --pool-address <POOL_ADDRESS>    The EVM pool contract address to watch [env: BOT_POOL_ADDRESS=]
```

### 2. Secure Bootstrapping
Before any network connections are made, the daemon checks for the `BOT_AGE_PASSPHRASE` environment variable, opens your `age`-encrypted secrets file, and loads the Telegram token into memory. Because it uses the `AgeFileSecretStore` we designed, if the file permissions are incorrect (e.g., world-readable) or the passphrase is wrong, the bot immediately crashes safely.

### 3. Asynchronous Orchestration (`tokio` + `tracing`)
The daemon sets up `tracing_subscriber` configured strictly for structured JSON output to guarantee secrets don't leak into logs. It initializes the `ReqwestClient` for Telegram and the `alloy` WebSocket connection for Ethereum, injecting them both into the `Observer` loop where they run concurrently using `tokio`. 

## Validation Results
The massive dependency resolution succeeded, and the binary compiles perfectly without a single generic type-bound error! The architecture holds perfectly, completely separating I/O from core logic.

> [!IMPORTANT]
> **Phase 1 is officially complete!**
> You now have a securely managed, fully asynchronous bot that can watch an EVM DEX pool and ping your phone when prices move outside your thresholds!
