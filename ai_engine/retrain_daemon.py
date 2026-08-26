import os
import time
import shutil
from datetime import datetime

from data_loader import load_data, resample_to_1m_buckets
from train import prepare_features, create_target, export_onnx

def log(msg):
    print(f"[{datetime.now().isoformat()}] {msg}")

def run_retraining_cycle(archives_dir, model_path="model.onnx", min_accuracy=0.55):
    log("Starting retraining cycle...")
    
    raw_df = load_data(archives_dir)
    if raw_df.empty:
        log("No data found in archives. Skipping cycle.")
        return
        
    resampled_df = resample_to_1m_buckets(raw_df)
    features_df = prepare_features(resampled_df)
    final_df = create_target(features_df, horizon_minutes=5)
    
    if len(final_df) < 500:
        log(f"Not enough data to retrain securely (Rows: {len(final_df)}). Skipping cycle.")
        return
        
    # We will reuse train_model which does an 80/20 train/test split natively and evaluates it
    # We need to modify it or just capture its printed accuracy. Wait, train_model doesn't return accuracy.
    # Let's write custom training block to get the accuracy back.
    
    from sklearn.model_selection import train_test_split
    from sklearn.ensemble import RandomForestClassifier
    from sklearn.metrics import accuracy_score
    import joblib
    
    features = ['price', 'rsi', 'macd', 'macd_signal', 'macd_diff']
    X = final_df[features]
    y = final_df['target']
    
    X_train, X_test, y_train, y_test = train_test_split(X, y, test_size=0.2, shuffle=False)
    
    log(f"Training new Random Forest on {len(X_train)} samples...")
    clf = RandomForestClassifier(n_estimators=100, max_depth=5, random_state=int(time.time()))
    clf.fit(X_train, y_train)
    
    log("Evaluating new model on test split...")
    y_pred = clf.predict(X_test)
    acc = accuracy_score(y_test, y_pred)
    log(f"Model accuracy on recent data: {acc:.4f}")
    
    if acc > min_accuracy:
        log(f"Accuracy {acc:.4f} > {min_accuracy:.4f}. Model meets deployment threshold!")
        
        # Export to a temporary ONNX file
        temp_model_path = model_path + ".tmp"
        
        # We need num_features which is 5
        export_onnx(clf, len(features), temp_model_path)
        
        # Atomic rename to overwrite existing model safely
        try:
            os.replace(temp_model_path, model_path)
            log(f"Successfully hot-swapped {model_path}!")
        except Exception as e:
            log(f"Error during atomic swap: {e}")
            
    else:
        log(f"Accuracy {acc:.4f} is too low (Threshold: {min_accuracy:.4f}). Discarding model to prevent degradation.")

def main():
    # Root of the repo where model.onnx is stored
    base_dir = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    archives_dir = os.environ.get("ARCHIVES_DIR", os.path.join(base_dir, "archives"))
    model_path = os.environ.get("MODEL_PATH", os.path.join(base_dir, "model.onnx"))
    
    # Check interval in seconds (default 1 hour = 3600 seconds)
    interval = int(os.environ.get("RETRAIN_INTERVAL_SECS", 3600))
    min_accuracy = float(os.environ.get("MIN_ACCURACY_THRESHOLD", 0.55))
    
    log(f"Started Continuous Learning Daemon. Retraining every {interval}s. Min accuracy: {min_accuracy:.4f}")
    
    while True:
        try:
            run_retraining_cycle(archives_dir, model_path, min_accuracy)
        except Exception as e:
            log(f"Error during retraining cycle: {e}")
            
        log(f"Sleeping for {interval} seconds...")
        time.sleep(interval)

if __name__ == "__main__":
    main()
