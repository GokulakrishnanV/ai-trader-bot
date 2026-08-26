import os
import gzip
import csv
import time
import random

def generate():
    archives_dir = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "archives")
    os.makedirs(archives_dir, exist_ok=True)
    
    filename = os.path.join(archives_dir, "WETH_USDC_100_200.csv.gz")
    
    print(f"Generating mock data at {filename}...")
    
    now = int(time.time())
    start = now - 3600 * 24 * 7 # 7 days ago
    
    price = 2000.0
    
    with gzip.open(filename, 'wt', newline='') as f:
        writer = csv.writer(f)
        writer.writerow(["pair", "price", "timestamp_secs"]) # Rust may or may not write this, let's write it
        
        # generate a tick every 30 seconds for 7 days
        for ts in range(start, now, 30):
            # random walk
            price += random.uniform(-5.0, 5.0)
            writer.writerow(["WETH/USDC", f"{price:.2f}", ts])

if __name__ == "__main__":
    generate()
    print("Done!")
