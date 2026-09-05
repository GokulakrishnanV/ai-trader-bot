import os
import pandas as pd
from ta.momentum import RSIIndicator
from ta.trend import MACD
from sklearn.ensemble import RandomForestClassifier
from sklearn.model_selection import train_test_split
from sklearn.metrics import classification_report, accuracy_score
import joblib

# ONNX specific imports
from skl2onnx import convert_sklearn
from skl2onnx.common.data_types import FloatTensorType

from data_loader import load_data, resample_to_1m_buckets

def prepare_features(df):
    """
    Computes RSI and MACD features.
    """
    if df.empty:
        return df
        
    print("Computing technical features (RSI, MACD)...")
    
    # Sort just in case
    df = df.sort_values(by='datetime')
    
    # Calculate RSI (14 periods)
    rsi_indicator = RSIIndicator(close=df['price'], window=14)
    df['rsi'] = rsi_indicator.rsi()
    
    # Calculate MACD (12, 26, 9)
    macd_indicator = MACD(close=df['price'], window_slow=26, window_fast=12, window_sign=9)
    df['macd'] = macd_indicator.macd()
    df['macd_signal'] = macd_indicator.macd_signal()
    df['macd_diff'] = macd_indicator.macd_diff()
    
    # Drop rows with NaN (early periods before indicators have enough data)
    df = df.dropna()
    
    return df

def create_target(df, horizon_minutes=5):
    """
    Creates a target label: 1 if price is strictly higher `horizon_minutes` from now, else 0.
    """
    print(f"Creating prediction target (horizon: {horizon_minutes}m)...")
    
    # Shift price backwards to get the future price at the current row
    df['future_price'] = df.groupby('pair')['price'].shift(-horizon_minutes)
    
    # Drop rows at the very end that have no future price
    df = df.dropna(subset=['future_price'])
    
    # Target: 1 if future > current, else 0
    df['target'] = (df['future_price'] > df['price']).astype(int)
    
    return df

def train_model(df):
    if df.empty:
        print("No data available to train model.")
        return None
        
    features = ['price', 'rsi', 'macd', 'macd_signal', 'macd_diff']
    
    X = df[features]
    y = df['target']
    
    if len(X) < 100:
        print(f"Warning: Very little data available ({len(X)} rows). Model may be inaccurate.")
        
    X_train, X_test, y_train, y_test = train_test_split(X, y, test_size=0.2, shuffle=False) # Time series, no shuffle
    
    print(f"Training RandomForestClassifier on {len(X_train)} samples...")
    clf = RandomForestClassifier(n_estimators=100, max_depth=5, random_state=42)
    clf.fit(X_train, y_train)
    
    print("Evaluating model...")
    y_pred = clf.predict(X_test)
    acc = accuracy_score(y_test, y_pred)
    print(f"Accuracy: {acc:.4f}")
    
    # To prevent error if a class is missing in test set
    if len(set(y_test)) > 1:
        print(classification_report(y_test, y_pred))
        
    return clf, len(features)

def export_onnx(model, num_features, output_path="model.onnx"):
    print(f"Exporting model to ONNX format at {output_path}...")
    initial_type = [('float_input', FloatTensorType([None, num_features]))]
    
    # Use standard RandomForestClassifier conversion with zipmap=False so probabilities are exported as a float tensor
    options = {type(model): {"zipmap": False}}
    onnx_model = convert_sklearn(model, initial_types=initial_type, options=options, target_opset=12)
    
    with open(output_path, "wb") as f:
        f.write(onnx_model.SerializeToString())
    print("ONNX export complete.")

def main():
    import argparse
    parser = argparse.ArgumentParser(description="Train AI trading model and export ONNX")
    parser.add_argument("--data", help="Path to raw CSV or archives directory", default=None)
    parser.add_argument("--output", help="Output path for model.onnx", default=None)
    parser.add_argument("--allow-synthetic", action="store_true", help="Allow synthetic random-walk data augmentation if historical bars < 60", default=False)
    args = parser.parse_args()

    project_root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    archives_dir = args.data if args.data and os.path.isdir(args.data) else os.path.join(project_root, "archives")
    fallback_csv = args.data if args.data and os.path.isfile(args.data) else os.path.join(project_root, "test_data.csv")

    raw_df = load_data(archives_dir, fallback_csv=fallback_csv)
    if raw_df.empty:
        print("Error: No data loaded.")
        return
        
    resampled_df = resample_to_1m_buckets(raw_df)
    if len(resampled_df) < 60:
        if not args.allow_synthetic:
            print(f"Error: Only {len(resampled_df)} minute bars available (<60 required for MACD/RSI). Supply more historical data or use --allow-synthetic to enable test augmentation.")
            return
        print(f"Warning: Only {len(resampled_df)} minute bars available (<60 required for MACD/RSI). Augmenting dataset with synthetic random-walk bars from seed price...")
        import numpy as np
        np.random.seed(42)
        base_price = float(raw_df['price'].iloc[0]) if not raw_df.empty else 2500.0
        n_bars = 300
        returns = np.random.normal(0.0001, 0.002, n_bars)
        price_series = base_price * np.exp(np.cumsum(returns))
        resampled_df = pd.DataFrame({
            'datetime': pd.date_range(start='2024-01-01', periods=n_bars, freq='1min'),
            'pair': 'WETH/USDC',
            'price': price_series
        })

    features_df = prepare_features(resampled_df)
    final_df = create_target(features_df, horizon_minutes=5)
    
    model_res = train_model(final_df)
    if model_res is None:
        print("Error: Model training returned None.")
        return
        
    model, num_features = model_res
    
    if model is not None:
        # Save standard joblib model
        joblib_path = os.path.join(project_root, "model.joblib")
        joblib.dump(model, joblib_path)
        print(f"Model saved to {joblib_path}")
        
        # Save ONNX model
        onnx_path = args.output if args.output else os.path.join(project_root, "model.onnx")
        export_onnx(model, num_features, onnx_path)

        # Also mirror to data/model.onnx if data directory exists
        data_dir = os.path.join(project_root, "data")
        if os.path.isdir(data_dir):
            data_onnx = os.path.join(data_dir, "model.onnx")
            export_onnx(model, num_features, data_onnx)

if __name__ == "__main__":
    main()
