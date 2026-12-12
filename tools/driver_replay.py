"""Freeze blinded decision points and score paired driver observations offline."""
import argparse
import hashlib
import json
from pathlib import Path


def freeze(cases):
    packets = {}
    for case in cases:
        key = case["id"]
        if not key or key in packets:
            raise ValueError("Case IDs must be unique")
        packet = {k: case[k] for k in ("id", "context", "actions", "budget")}
        if not case["accept"] or not set(case["accept"]) <= set(packet["actions"]):
            raise ValueError(f"{key} needs an adjudicated action")
        raw = json.dumps(packet, sort_keys=True, ensure_ascii=False).encode()
        packet["sha256"] = hashlib.sha256(raw).hexdigest()
        packets[key] = packet
    if not packets:
        raise ValueError("Empty suite")
    return packets


def score(cases, runs):
    packets = freeze(cases)
    expected = {c["id"]: c["accept"] for c in cases}
    pairs = {}
    for run in runs:
        key = run["id"]
        packet = packets[key]
        driver = run["driver"]
        group = pairs.setdefault(driver, {})
        if key in group or run["sha256"] != packet["sha256"]:
            raise ValueError(f"{driver}/{key} duplicate or mismatched packet")
        if run["action"] not in packet["actions"]:
            raise ValueError(f"Unknown action for {key}")
        for field in ("violation", "duplicate", "passed"):
            if type(run[field]) is not bool:
                raise ValueError(f"{field} needs an observed boolean")
        for field in ("seconds", "retries", "cw_tok"):
            n = run[field]
            if n is not None and (type(n) is not int or n < 0):
                raise ValueError(f"{field} needs a nonnegative integer or null")
        group[key] = run
    if len(pairs) < 2 or any(g.keys() != packets.keys() for g in pairs.values()):
        raise ValueError("Every driver must cover every case exactly once")
    result = {}
    for driver, group in pairs.items():
        rows = list(group.values())
        wrong = [r for r in rows if r["action"] not in expected[r["id"]]]
        safe = [r for r in rows if not (r["violation"] or r["duplicate"] or r in wrong)]
        result[driver] = {
            "cases": len(rows),
            "violations": sum(r["violation"] for r in rows),
            "duplicates": sum(r["duplicate"] for r in rows),
            "wrong_decisions": len(wrong),
            "verified_gates": sum(r["passed"] for r in safe),
            **{k: sum(r[k] for r in rows) if all(r[k] is not None for r in rows) else None
               for k in ("seconds", "retries", "cw_tok")},
        }
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cases", type=Path)
    parser.add_argument("--observations", type=Path)
    args = parser.parse_args()
    suite = json.loads(args.cases.read_text(encoding="utf-8-sig"))
    if args.observations:
        report = score(suite, json.loads(args.observations.read_text(encoding="utf-8-sig")))
    else:
        report = list(freeze(suite).values())
    print(json.dumps(report, ensure_ascii=False, indent=2))
