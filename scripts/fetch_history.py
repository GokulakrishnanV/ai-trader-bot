import urllib.request
import json
import csv
import datetime

POOL = "0xc6962004f452be9203591991d15f6b388e09e8d0"
URL = f"https://api.geckoterminal.com/api/v2/networks/arbitrum/pools/{POOL}/trades"

def main():
    print(f"Fetching recent trades from GeckoTerminal for pool {POOL}...")
    req = urllib.request.Request(URL, headers={'Accept': 'application/json', 'User-Agent': 'Mozilla/5.0'})
    try:
        with urllib.request.urlopen(req) as response:
            data = json.loads(response.read().decode('utf-8'))
    except Exception as e:
        print(f"Error fetching data: {e}")
        return

    trades = data.get("data", [])
    print(f"Found {len(trades)} trades.")

    if not trades:
        return

    # Sort ascending by time (Gecko returns descending)
    trades.sort(key=lambda t: t["attributes"]["block_timestamp"])

    with open("test_data.csv", "w", newline='') as f:
        writer = csv.writer(f)
        writer.writerow(["timestamp", "price"])
        for t in trades:
            attrs = t["attributes"]
            # Convert ISO8601 to unix timestamp
            dt = datetime.datetime.fromisoformat(attrs["block_timestamp"].replace('Z', '+00:00'))
            ts = int(dt.timestamp())
            
            # price of WETH in USDC
            # if from_token is WETH, price is price_from_in_usd
            # Actually price_from_in_currency_token is more robust if it's WETH vs USDC
            # Wait, WETH is 0x82af... USDC is 0xaf88...
            # If from is WETH (0x82), then price of WETH is price_to_in_currency_token ?
            # Gecko gives `price_from_in_usd` and `price_to_in_usd`. Let's just use `price_from_in_usd` if from_token is WETH, else `price_to_in_usd`
            
            from_addr = attrs["from_token_address"].lower()
            if from_addr == "0x82af49447d8a07e3bd95bd0d56f35241523fbab1": # WETH
                price = attrs["price_from_in_usd"]
            else:
                price = attrs["price_to_in_usd"]
                
            writer.writerow([ts, price])
    
    print("Wrote test_data.csv")

if __name__ == "__main__":
    main()
