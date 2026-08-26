# Bot Setup Guide

Here is a step-by-step guide to acquiring all the required values and securely running the `botd` daemon.

## 1. Creating the Age-Encrypted Secrets File

We built the `AgeFileSecretStore` to expect a **symmetric passphrase** and strictly requires the file to be readable only by your user (`chmod 600`) to prevent other processes from snooping.

### Step 1: Install `age`
If you don't have it, install `age` (a modern, simple file encryption tool):
```bash
# macOS
brew install age
# Ubuntu/Debian
sudo apt install age
```

### Step 2: Create a plaintext secrets file
Create a temporary plaintext file named `secrets.env`. The daemon expects the file format to be exactly `KEY=value`. We only need one key for now:
```bash
echo "TELEGRAM_BOT_TOKEN=your_token_here" > secrets.env
```

### Step 3: Encrypt the file
Use `age` to symmetrically encrypt it. It will prompt you for a passphrase. Pick a strong one, as you will need to provide this exact passphrase to the bot via the `BOT_AGE_PASSPHRASE` environment variable.
```bash
age -p secrets.env > secrets.age
```

### Step 4: Secure the file
Our store explicitly rejects files that are world-readable. Lock it down:
```bash
chmod 600 secrets.age
```
> [!IMPORTANT]
> **Delete the plaintext file**  
> Run `rm secrets.env` immediately after encrypting so it doesn't accidentally leak.

---

## 2. Getting the WSS (WebSocket) URL

The bot needs to stream real-time events, which means you need an RPC endpoint that supports WebSockets (`wss://`), not just `https://`.

1. Go to a node provider like [Alchemy](https://alchemy.com) or [Infura](https://infura.io) (both have generous free tiers).
2. Create an account and create a new **App/Project**.
3. Select the network you want to trade on (e.g., Ethereum Mainnet, Base, or Arbitrum).
4. Look for the **API Key** or **Endpoints** section and copy the **WebSocket URL**. It should look something like:
   `wss://eth-mainnet.g.alchemy.com/v2/YOUR_API_KEY`

---

## 3. Getting the Pool Address

The daemon watches a specific DEX pool (like a Uniswap V3 pool) for `Swap` events.

1. Go to [DexScreener](https://dexscreener.com) or [Uniswap Info](https://info.uniswap.org/).
2. Search for the token pair you want to watch (e.g., `WETH / USDC`).
3. Under the pair details on the right side of DexScreener, look for **Pair** (or Pool Address) and copy that contract address.
   *(Example: the Uniswap V3 USDC/WETH 0.05% pool on Ethereum is `0x88e6A0c2dDD26FEEb64F039a2c41296FcB3f5640`)*.

---

## 4. Getting the Telegram Chat ID & Token

You need to create a bot on Telegram and get the ID of the chat where it will send signals.

1. Open Telegram and search for `@BotFather`.
2. Send `/newbot`, give it a name, and copy the **HTTP API Token**. Put this inside your `secrets.env` file in Step 1.
3. Open a chat with your newly created bot and send a test message (e.g., "Hello").
4. Visit this URL in your browser, replacing `<YOUR_TOKEN>` with the token from BotFather:
   `https://api.telegram.org/bot<YOUR_TOKEN>/getUpdates`
5. In the JSON response, look for `"chat": {"id": 123456789}`. Copy that number — that is your `--chat-id`.

---

## 5. Running the Bot!

Once you have everything, open a terminal, navigate to your `bot_trader` directory, and launch the daemon:

```bash
# 1. Provide the passphrase as an environment variable (so it doesn't show in process logs)
export BOT_AGE_PASSPHRASE="the_passphrase_you_used_in_step_3"

# 2. Run the bot
cargo run -p botd -- \
  --rpc-url "wss://eth-mainnet.g.alchemy.com/v2/YOUR_API_KEY" \
  --secrets-file "/path/to/secrets.age" \
  --chat-id "123456789" \
  --pool-address "0x88e6A0c2dDD26FEEb64F039a2c41296FcB3f5640" \
  --threshold-pct "1.0"
```
