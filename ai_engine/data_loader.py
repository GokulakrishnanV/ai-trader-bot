import os
import glob
import pandas as pd

def load_data(archives_dir, fallback_csv=None):
    """
    Finds all .csv.gz files in the archives directory and loads them into a single pandas DataFrame.
    If no archive files are found, falls back to fallback_csv if provided and exists.
    """
    search_pattern = os.path.join(archives_dir, "*.csv.gz")
    file_list = glob.glob(search_pattern)
    
    if not file_list:
        print(f"No archive files found in {archives_dir}")
        if fallback_csv and os.path.exists(fallback_csv):
            print(f"Loading fallback dataset from {fallback_csv}...")
            df = pd.read_csv(fallback_csv)
            if 'pair' not in df.columns:
                df['pair'] = 'WETH/USDC'
            if 'timestamp_secs' not in df.columns and 'timestamp' in df.columns:
                df['timestamp_secs'] = df['timestamp']
            df['price'] = pd.to_numeric(df['price'], errors='coerce')
            df['timestamp_secs'] = pd.to_numeric(df['timestamp_secs'], errors='coerce')
            df = df.dropna().sort_values(by='timestamp_secs').drop_duplicates(subset=['pair', 'timestamp_secs'])
            return df
        return pd.DataFrame()
        
    print(f"Found {len(file_list)} archive files. Loading data...")
    
    df_list = []
    # Our Rust archiver doesn't write a header by default (we used default csv serialization which writes headers based on struct fields, but let's assume it has headers).
    # The struct fields were: pair, price, timestamp_secs
    for file in file_list:
        try:
            df = pd.read_csv(file, compression='gzip')
            # Fallback if no header was written
            if "timestamp_secs" not in df.columns:
                df = pd.read_csv(file, compression='gzip', names=["pair", "price", "timestamp_secs"])
            df_list.append(df)
        except Exception as e:
            print(f"Failed to read {file}: {e}")
            
    if not df_list:
        return pd.DataFrame()
        
    combined_df = pd.concat(df_list, ignore_index=True)
    
    # Clean data
    combined_df['price'] = pd.to_numeric(combined_df['price'], errors='coerce')
    combined_df['timestamp_secs'] = pd.to_numeric(combined_df['timestamp_secs'], errors='coerce')
    combined_df = combined_df.dropna()
    
    # Sort and remove exact duplicates
    combined_df = combined_df.sort_values(by='timestamp_secs').drop_duplicates(subset=['pair', 'timestamp_secs'])
    
    return combined_df

def resample_to_1m_buckets(df):
    """
    Resamples raw tick data to 1-minute close prices.
    Assumes df has 'timestamp_secs' and 'price'.
    """
    if df.empty:
        return df
        
    # Convert timestamp to datetime
    df['datetime'] = pd.to_datetime(df['timestamp_secs'], unit='s')
    
    # Set as index
    df = df.set_index('datetime')
    
    # Group by pair and resample to 1 minute, taking the last price
    # We only have 1 pair normally, but groupby handles multiple pairs nicely
    resampled = df.groupby('pair')['price'].resample('1min').last().reset_index()
    
    # Forward fill missing minutes (if no ticks happened, price stayed same)
    resampled['price'] = resampled.groupby('pair')['price'].ffill()
    
    # Drop completely empty rows at the beginning
    resampled = resampled.dropna()
    
    return resampled
