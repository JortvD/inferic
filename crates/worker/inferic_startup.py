"""Structured timings around the pinned vLLM startup phases."""

import json
import time
from contextlib import contextmanager
from functools import wraps
from pathlib import Path


def emit(stage, start_ms, elapsed_ms, status):
    payload = {
        "stage": stage,
        "start_ms": start_ms,
        "elapsed_ms": elapsed_ms,
        "status": status,
    }
    print("INFERIC_STARTUP " + json.dumps(payload, separators=(",", ":")), flush=True)


@contextmanager
def phase(stage):
    start_ms = time.time_ns() // 1_000_000
    began = time.monotonic_ns()
    emit(stage, start_ms, 0, "running")
    status = "failed"
    try:
        yield
        status = "done"
    finally:
        emit(stage, start_ms, (time.monotonic_ns() - began) // 1_000_000, status)


def timed(stage):
    def decorate(function):
        @wraps(function)
        def run(*args, **kwargs):
            with phase(stage):
                return function(*args, **kwargs)

        return run

    return decorate


def skipped(stage):
    emit(stage, time.time_ns() // 1_000_000, 0, "skipped")


def wait_for_weights():
    marker = Path("/inferic-weights/ready")
    if marker.is_file():
        return
    with phase("wait_weights"):
        deadline = time.monotonic() + 300
        while not marker.is_file():
            if time.monotonic() >= deadline:
                raise TimeoutError("Inferic timed out waiting for verified model weights")
            time.sleep(0.1)
