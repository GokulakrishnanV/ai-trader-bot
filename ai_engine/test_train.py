import numpy as np
import pandas as pd
import pytest

from train import LABEL_HORIZON_BARS, baseline_metrics, chronological_split, promotion_decision


def frame(n):
    return pd.DataFrame({"bar_open_utc": np.arange(n) * 60, "x": np.arange(n), "up": np.arange(n) % 2})


def test_split_keeps_time_order_and_purges_the_label_horizon():
    train, test = chronological_split(frame(1000), test_fraction=0.3)
    assert test["bar_open_utc"].min() == 700 * 60
    # Training rows whose 15-minute label reaches into the test period are dropped.
    assert train["bar_open_utc"].max() == (700 - LABEL_HORIZON_BARS - 1) * 60
    assert train["bar_open_utc"].is_monotonic_increasing


def test_split_rejects_input_out_of_time_order():
    shuffled = frame(100).sample(frac=1, random_state=0)
    with pytest.raises(ValueError):
        chronological_split(shuffled, test_fraction=0.3)


def test_baselines_use_training_rate_and_test_majority():
    y_train = np.array([1, 1, 1, 0])  # 75% up
    y_test = np.array([0, 0, 0, 1])
    base = baseline_metrics(y_train, y_test)
    assert base["majority_accuracy"] == 0.75
    assert base["log_loss"] == pytest.approx(-(3 * np.log(0.25) + np.log(0.75)) / 4)


def test_promotion_requires_beating_both_baselines():
    base = {"log_loss": 0.69, "majority_accuracy": 0.52}
    assert promotion_decision({"log_loss": 0.68, "accuracy": 0.53}, base)[0]
    assert not promotion_decision({"log_loss": 0.70, "accuracy": 0.60}, base)[0]
    assert not promotion_decision({"log_loss": 0.60, "accuracy": 0.52}, base)[0]
