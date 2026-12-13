#!/usr/bin/env python3
"""
Example cross-language bot communicating with `gateway::ProcessBot` via NDJSON.

Protocol:
- Gateway pushes one JSON line (`TickInput`) per tick to stdin (never blocked on bot thinking).
- Bot writes one JSON line (`TickOutput`) per tick to stdout:
    {"tick": <u64>, "status": "Ready" | "NotReady", "commands": [...]}
"""

import json
import queue
import sys
import threading
import uuid


SYMBOL = "BTC/USDT"
ONE_QUARTER_BTC = 250_000  # amount_scale = 6 => 0.25 BTC


def make_limit_buy(ask_price: int, amount: int) -> dict:
    return {
        "PlaceOrder": {
            "symbol": SYMBOL,
            "client_order_id": str(uuid.uuid4()),
            "side": "Buy",
            "amount": amount,
            "order_type": {
                "Limit": {
                    "post_only": False,
                    "price": ask_price,
                    "tif": "IOC",
                }
            },
        }
    }


def make_market_buy(amount: int) -> dict:
    return {
        "PlaceOrder": {
            "symbol": SYMBOL,
            "client_order_id": str(uuid.uuid4()),
            "side": "Buy",
            "amount": amount,
            "order_type": "Market",
        }
    }


def emit(output: dict) -> None:
    sys.stdout.write(json.dumps(output) + "\n")
    sys.stdout.flush()


def main() -> None:
    inbox: queue.Queue = queue.Queue()

    # Dedicated reader thread keeps consuming TickInput lines even while strategy
    # logic takes multiple ticks or sleeps, matching the split Input/Output model.
    def reader_loop() -> None:
        for raw_line in sys.stdin:
            line = raw_line.strip()
            if not line:
                continue
            inbox.put(json.loads(line))
        inbox.put(None)

    threading.Thread(target=reader_loop, daemon=True).start()

    latest_bbo = None
    thinking_until_tick = None
    executions_seen = 0
    ticks_seen = 0

    while True:
        msg = inbox.get()
        if msg is None:
            break

        ticks_seen += 1
        tick = msg["tick"]
        for ev in msg.get("events", []):
            if "Execution" in ev:
                executions_seen += 1

        snapshot = msg.get("snapshot")
        if snapshot and SYMBOL in snapshot.get("bbo", {}):
            latest_bbo = snapshot["bbo"][SYMBOL]

        # Simulate a multi-tick computation started on tick 2 and finished on tick 4:
        # on ticks 2 and 3 the bot returns `NotReady` immediately while still ingesting
        # fresh ticks and BBO snapshots above.
        if tick == 2 and thinking_until_tick is None:
            thinking_until_tick = 4
            emit({"tick": tick, "status": "NotReady", "commands": []})
            continue

        if thinking_until_tick is not None:
            if tick < thinking_until_tick:
                emit({"tick": tick, "status": "NotReady", "commands": []})
                continue
            thinking_until_tick = None
            commands = []
            if latest_bbo and latest_bbo.get("ask"):
                commands.append(make_limit_buy(latest_bbo["ask"]["price"], ONE_QUARTER_BTC))
            else:
                commands.append(make_market_buy(ONE_QUARTER_BTC))
            emit({"tick": tick, "status": "Ready", "commands": commands})
            continue

        # Regular periodic taker signal every 5 ticks once book has liquidity.
        commands = []
        if tick >= 5 and tick % 5 == 0 and latest_bbo and latest_bbo.get("ask"):
            commands.append(make_limit_buy(latest_bbo["ask"]["price"], ONE_QUARTER_BTC))

        emit({"tick": tick, "status": "Ready", "commands": commands})

    print(
        f"[python_bot] shutting down after ticks={ticks_seen}, executions_seen={executions_seen}",
        file=sys.stderr,
    )


if __name__ == "__main__":
    main()
