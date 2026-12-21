"""Summarize a completed local samples.jsonl without launching a peer."""
import json
from pathlib import Path
import sys
from run import stats, check


def report(rows):
    check(len(rows)==20 and len(rows[-1]["input"]["timings"])==100, "incomplete samples")
    logins = [r["login"] for r in rows]
    last = rows[-1]
    for key in ("cert_ms","ready_ms","first_packet_ms","complete_ms","decode_s","compare_s"):
        print(key, stats([r[key]*(1000 if key.endswith("_s") else 1) for r in logins]))
    for key in last["input"]["timings"][0]:
        print(key,stats([r[key] for r in last["input"]["timings"]]))
    for phase, data in (("login",logins),("input",[last["input"]]),
                        ("scroll",[last["scroll"]]),("idle",[last["idle"]])):
        totals = {k:sum(row[k] for row in data) for k in data[0] if isinstance(data[0][k],(int,float))
                  and not k.endswith("_ms")}
        print(phase,totals)
        net = "peer_rdp_through_close" if phase=="idle" else "peer_rdp"
        print("peer in/out", [sum(r[net][i] for r in data) for i in range(2)])
        for name in ("helper","peer","python"):
            cpu = sum(r[name]["cpu_s"] for r in data)
            print(name,"cpu s / % of one core / max lifetime peak MiB / max end MiB",
                  round(cpu,4),round(cpu*100/totals["wall_s"],2),
                  *(round(max(r[name][k] for r in data)/2**20,2) for k in ("peak_ws","end_ws")))


if __name__ == "__main__":
    samples = Path(sys.argv[1])
    check(samples.name=="samples.jsonl" and samples.is_file(), "expected local samples.jsonl")
    report([json.loads(line) for line in samples.read_text().splitlines()])
