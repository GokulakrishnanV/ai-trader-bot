"""Trains the AI signal model and exports it to ONNX, but only if it beats a
naive baseline on later data it never saw.

Features come from the Rust backtester (`--export-features`), the same code
the live engine runs, so training and live inference cannot disagree:

    ./target/release/backtester --klines data/history/binance \
        --export-features data/history/features.csv
    ai_engine/venv/bin/python ai_engine/train.py \
        --features data/history/features.csv --output data/model.onnx
"""

import argparse
import os
import sys

import numpy as np
import onnxruntime
import pandas as pd
from skl2onnx import convert_sklearn
from skl2onnx.common.data_types import FloatTensorType
from sklearn.ensemble import RandomForestClassifier
from sklearn.metrics import accuracy_score, log_loss

# Must match signal::features::AI_FEATURE_NAMES in the Rust engine.
FEATURES = ["ret_1", "ret_5", "ret_15", "ret_30", "volatility_30", "rsi_14", "macd_hist_pct"]
# Must match LABEL_HORIZON_BARS in bin/backtester/src/export.rs.
LABEL_HORIZON_BARS = 15


def chronological_split(df, test_fraction):
    """Splits rows into an earlier training set and a later test set.

    The last LABEL_HORIZON_BARS training rows are dropped ("purged"): their
    labels look into the test period, which would leak test information.
    """
    if not df["bar_open_utc"].is_monotonic_increasing:
        raise ValueError("rows must be in time order")
    cut = int(len(df) * (1 - test_fraction))
    return df.iloc[: max(cut - LABEL_HORIZON_BARS, 0)], df.iloc[cut:]


def baseline_metrics(y_train, y_test):
    """What a model with no skill scores on the test set.

    log_loss: always predicting the training set's up-rate.
    majority_accuracy: always guessing the test set's more common outcome.
    """
    rate = float(np.mean(y_train))
    return {
        "log_loss": log_loss(y_test, np.full(len(y_test), rate), labels=[0, 1]),
        "majority_accuracy": max(float(np.mean(y_test)), 1 - float(np.mean(y_test))),
    }


def promotion_decision(model, baseline):
    """A model ships only if it beats both no-skill baselines on held-out data."""
    if model["log_loss"] >= baseline["log_loss"]:
        return False, f"log-loss {model['log_loss']:.5f} does not beat baseline {baseline['log_loss']:.5f}"
    if model["accuracy"] <= baseline["majority_accuracy"]:
        return False, f"accuracy {model['accuracy']:.4f} does not beat majority guess {baseline['majority_accuracy']:.4f}"
    return True, "beats both baselines"


def export_onnx(model, output_path, sample):
    """Writes the model as ONNX after checking ONNX Runtime reproduces sklearn's probabilities."""
    onnx_model = convert_sklearn(
        model,
        initial_types=[("float_input", FloatTensorType([None, len(FEATURES)]))],
        # Plain probability tensor (not a list of dicts): the Rust engine reads output 1, column 1.
        options={type(model): {"zipmap": False}},
        target_opset=12,
    )
    session = onnxruntime.InferenceSession(onnx_model.SerializeToString())
    onnx_probs = session.run(None, {"float_input": sample.astype(np.float32)})[1]
    drift = float(np.max(np.abs(onnx_probs - model.predict_proba(sample.astype(np.float32)))))
    if drift > 1e-4:
        raise RuntimeError(f"ONNX probabilities differ from sklearn by {drift}")

    temp_path = output_path + ".tmp"
    with open(temp_path, "wb") as f:
        f.write(onnx_model.SerializeToString())
    os.replace(temp_path, output_path)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--features", required=True, help="CSV from backtester --export-features")
    parser.add_argument("--output", required=True, help="where to write model.onnx if it passes")
    parser.add_argument("--test-fraction", type=float, default=0.3)
    args = parser.parse_args()

    df = pd.read_csv(args.features)
    missing = [c for c in FEATURES + ["bar_open_utc", "up"] if c not in df.columns]
    if missing:
        sys.exit(f"feature file lacks columns {missing}; re-export with the current backtester")

    train, test = chronological_split(df, args.test_fraction)
    x_train, y_train = train[FEATURES].to_numpy(), train["up"].to_numpy()
    x_test, y_test = test[FEATURES].to_numpy(), test["up"].to_numpy()
    print(f"train rows {len(train):,} (up {y_train.mean():.2%}), test rows {len(test):,} (up {y_test.mean():.2%})")

    # Shallow trees with large leaves: minute-level returns are mostly noise,
    # and a flexible model memorizes it.
    model = RandomForestClassifier(n_estimators=200, max_depth=6, min_samples_leaf=500, n_jobs=-1, random_state=42)
    model.fit(x_train.astype(np.float32), y_train)

    probs = model.predict_proba(x_test.astype(np.float32))[:, 1]
    scores = {"log_loss": log_loss(y_test, probs, labels=[0, 1]), "accuracy": accuracy_score(y_test, probs >= 0.5)}
    baseline = baseline_metrics(y_train, y_test)
    confident = np.mean((probs >= 0.6) | (probs <= 0.4))
    print(f"model    log-loss {scores['log_loss']:.5f}  accuracy {scores['accuracy']:.4f}")
    print(f"baseline log-loss {baseline['log_loss']:.5f}  accuracy {baseline['majority_accuracy']:.4f}")
    print(f"test bars where the model is confident enough to trade (p>=0.6 or p<=0.4): {confident:.2%}")

    promote, reason = promotion_decision(scores, baseline)
    if not promote:
        sys.exit(f"NOT PROMOTED: {reason}. No model written.")
    export_onnx(model, args.output, x_test[:1000])
    print(f"PROMOTED ({reason}): wrote {args.output}. Next: backtest it with --engine ai before any live use.")


if __name__ == "__main__":
    main()
