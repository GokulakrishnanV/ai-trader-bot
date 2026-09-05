# Phase 4 & 6: Paper Trading & Risk Management Blueprint

## Goal
Implement a risk-managed simulated order execution engine that operates on live market data without placing real capital at risk.

## Architecture

### 1. `Executor` Trait Seam
Located in `crates/executor/src/paper.rs`, the `Executor` trait defines the interface for order routing:
```rust
pub trait Executor: Send + Sync {
    async fn execute(&self, signal: &Signal) -> Result<(), ExecutionError>;
    async fn update_tick(&self, tick: &Tick) -> Result<(), ExecutionError>;
}
```

### 2. Paper Trader (`PaperTrader`)
Simulates execution against local SQLite state:
- **`portfolio_balances` Table**: Tracks `pair`, `base_balance` (e.g. WETH, base commodity token), and `quote_balance` (e.g. USDC, quote settlement currency).
- **`paper_trades` Table**: Records every simulated fill: `id`, `pair`, `action` (BUY/SELL), `price`, `amount`, and `timestamp_secs`.
- **Execution Model**:
  - `BUY`: Spends `quote_balance` (USDC) to acquire `base_balance` (WETH) at `tick.price`, accounting for configured simulated fee percentages (`fee_pct`).
  - `SELL`: Liquidates `base_balance` (WETH) back to `quote_balance` (USDC) at `tick.price`.
  - Enforces minimum balance validations (`ExecutionError::InsufficientFunds`).

### 3. Risk Controls
1. **Hard Stop-Loss (`stop_loss_pct`)**:
   - Monitored on every tick via `Executor::update_tick`.
   - If market price drops by more than `stop_loss_pct` below the position's weighted average entry price, an emergency market sell is executed.
2. **Maximum Drawdown (`max_drawdown_pct`)**:
   - Tracks portfolio High Water Mark (HWM) across total equity (`quote_balance + base_balance * price`).
   - If current equity falls by `max_drawdown_pct` below HWM, trading execution is frozen to preserve capital.

## Safety Invariants
- Zero private keys or signing logic exist in `crates/executor`.
- All operations are local database updates inside SQLite.
