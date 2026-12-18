"""Fixed, small TASK-11 loopback read profile. No network target or credentials here."""
from concurrent.futures import ThreadPoolExecutor
from math import ceil
from random import Random
from time import perf_counter_ns

SEED = 11
REPEATS = 10
WORKERS = 2


def elapsed_ms(start):
    return round((perf_counter_ns() - start) / 1_000_000, 3)


def summarize(samples):
    """Successful calls only: any failed call aborts the entire profile."""
    ordered = sorted(samples)
    if not ordered:
        raise ValueError("no latency samples")
    return {"count": len(ordered), "errors": 0,
            "p50_ms": ordered[ceil(0.50 * len(ordered)) - 1],
            "p95_ms": ordered[ceil(0.95 * len(ordered)) - 1],
            "max_ms": ordered[-1]}


def profile(detail, listing):
    def measure(operation):
        start = perf_counter_ns()
        operation()  # Includes response decoding and content checks.
        return elapsed_ms(start)

    routes = {"detail": detail, "list": listing}
    first = {name: measure(op) for name, op in routes.items()}
    order = list(routes) * REPEATS
    Random(SEED).shuffle(order)
    start = perf_counter_ns()
    with ThreadPoolExecutor(max_workers=WORKERS) as pool:
        timings = list(pool.map(measure, [routes[name] for name in order]))
    return {"seed": SEED, "workers": WORKERS, "first_read_ms": first,
            "warm_elapsed_ms": elapsed_ms(start),
            "warm": {name: summarize(t for n, t in zip(order, timings) if name == n)
                     for name in routes}}
