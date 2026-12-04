"""Structured timings around the pinned vLLM startup phases."""

import json
import os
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
        # Use the same budget as vLLM's frontend-to-engine readiness handshake.
        deadline = time.monotonic() + int(os.environ.get("VLLM_ENGINE_READY_TIMEOUT_S", "600"))
        while not marker.is_file():
            if time.monotonic() >= deadline:
                raise TimeoutError("Inferic timed out waiting for verified model weights")
            time.sleep(0.1)


def measured_profile(function):
    """Publish an allowlisted snapshot after graph and attention resolution."""
    @wraps(function)
    def run(worker, *args, **kwargs):
        result = function(worker, *args, **kwargs)
        try:
            emit_profile(worker)
        except (AttributeError, OSError, TypeError, ValueError):
            print("INFERIC_PROFILE {}", flush=True)
        return result

    return run



def emit_profile(worker):
    runner = worker.model_runner
    config = worker.vllm_config
    manager = getattr(runner, "cudagraph_manager", None)
    breakable = getattr(manager, "breakable_cg_runner", None)
    groups = getattr(runner, "attn_groups", ())
    graph_mode = config.compilation_config.cudagraph_mode
    spec = getattr(runner, "speculative_config", None)
    payload = {
        "graph_mode": getattr(graph_mode, "name", None),
        "compile_mode": getattr(config.compilation_config.mode, "name", None),
        "capture_token_counts": sorted(manager.captured_token_counts()) if manager else [],
        "prefill_capture_token_counts": sorted({
            entry.batch_descriptor.num_tokens
            for entry in getattr(breakable, "entries", {}).values()
            if entry.capture is not None
        }),
        "attention_backends": sorted({group.backend.__name__
                                      for groups_per_cache in (groups or ())
                                      for group in groups_per_cache}),
        "kv_dtype": config.cache_config.cache_dtype,
        "kv_bytes": config.cache_config.kv_cache_memory_bytes,
        "gpu_memory_utilization": config.cache_config.gpu_memory_utilization,
        "kv_blocks": getattr(getattr(runner, "kv_cache_config", None), "num_blocks", None),
        "prefill_budget": config.scheduler_config.max_num_batched_tokens,
        "mtp_depth": getattr(spec, "num_speculative_tokens", 0),
        "speculation_method": getattr(spec, "method", None),
        "adaptive_verification": getattr(runner, "adaptive_verification", None) is not None,
        "handoff_connector": getattr(config.kv_transfer_config, "kv_connector", None),
    }
    data = json.dumps(payload, separators=(",", ":"))
    print("INFERIC_PROFILE " + data, flush=True)
    directory = Path("/inferic-profile")
    if directory.is_dir():
        path = directory / "resolved.json"
        pending = directory / "resolved.partial"
        pending.write_text(data)
        pending.replace(path)
