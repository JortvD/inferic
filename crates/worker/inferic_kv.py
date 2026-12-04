"""Stage vLLM's hybrid cache for active inference handoffs."""

import json
import logging
from pathlib import Path
from time import monotonic

from vllm.distributed.kv_transfer.kv_connector.v1.offloading_connector import (
    OffloadingConnector,
)
from vllm.v1.kv_offload.base import StoreTrigger

NOTICE = Path("/inferic-kv/export")
BLOCKS = NOTICE.with_name("blocks")
ACTIVE = NOTICE.with_name("active-cache.json")
LOGGER = logging.getLogger(__name__)


def prompt_boundary_candidates(scheduler, handoffs):
    """Keep recurrent state near the end of prefill, when vLLM still has it."""
    chunk_sizes = {
        config.group_idx: config.tokens_per_chunk
        for config in scheduler.config.kv_group_configs
        if config.requires_cow_source
    }
    selected = {}
    for request_id, entries in handoffs.items():
        status = scheduler._req_status.get(request_id)
        if status is None:
            continue
        prompt = status.req.num_prompt_tokens
        recent = [
            entry
            for entry in entries
            if entry[0] in chunk_sizes
            and 0 <= prompt - entry[2] < 2 * chunk_sizes[entry[0]]
        ]
        if recent:
            selected[request_id] = recent
    return selected



class InfericOffloadingConnector(OffloadingConnector):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.boundaries = {}
        self.export_paths = None
        self.last_export_scan = 0.0
        self.export_manifest_failed = False
        if self.connector_scheduler is not None:
            scheduler = self.scheduler
            mapper = scheduler.manager.secondary_tiers[0].file_mapper
            groups_path = Path(mapper.get_config_file_path()).with_name("inferic-groups.json")
            pending = groups_path.with_suffix(".partial")
            pending.write_text(json.dumps([
                group.group_idx for group in scheduler.config.kv_group_configs
            ]))
            pending.replace(groups_path)

    def request_finished_all_groups(self, request, block_ids):
        result = super().request_finished_all_groups(request, block_ids)
        self.boundaries.pop(request.request_id, None)
        return result

    def reset_cache(self):
        self.boundaries.clear()
        self.export_paths = None
        self.last_export_scan = 0.0
        return super().reset_cache()

    def publish_active_paths(self):
        now = monotonic()
        if now - self.last_export_scan < 0.05:
            return
        self.last_export_scan = now
        scheduler = self.scheduler
        mapper = scheduler.manager.secondary_tiers[0].file_mapper
        paths = set()
        for request_id, status in scheduler._req_status.items():
            if status.finished_signaled:
                continue
            keys = set(self.boundaries.get(request_id, ()))
            keys.update(key for _, _, key in status.load_key_ranges)
            for group, state in zip(status.config.kv_group_configs, status.group_states):
                if not group.requires_cow_source:
                    keys.update(state.offload_keys)
            paths.update(str(Path(mapper.get_file_name(key)).relative_to(BLOCKS)) for key in keys)
        if paths != self.export_paths:
            pending = ACTIVE.with_suffix(".partial")
            try:
                pending.write_text(json.dumps(sorted(paths)))
                pending.replace(ACTIVE)
            except OSError:
                if not self.export_manifest_failed:
                    LOGGER.warning("Could not publish the active GPU cache paths", exc_info=True)
                self.export_manifest_failed = True
                return
            self.export_manifest_failed = False
            self.export_paths = paths

    def build_connector_meta(self, scheduler_output):
        scheduler = self.scheduler
        compute = scheduler._store_handlers[StoreTrigger.ON_COMPUTE]
        handoff = scheduler._store_handlers.get(StoreTrigger.ON_HANDOFF)
        exporting = NOTICE.exists()
        # Bound aggregate GPU-to-CPU work on a busy engine.
        step_budget = max(256, min(8192, 16384 // max(1, len(scheduler._req_status))))
        for status in scheduler._req_status.values():
            status.max_offload_tokens = 0
            if exporting:
                status.max_offload_tokens = min(
                    (
                        next_chunk * group.tokens_per_chunk + max(group.tokens_per_chunk, step_budget)
                        for next_chunk, group in zip(compute._next_idxs(status), status.config.kv_group_configs)
                        if not group.requires_cow_source
                    ),
                    default=step_budget,
                )

        if handoff is None:
            result = super().build_connector_meta(scheduler_output)
            if exporting:
                self.publish_active_paths()
            return result
        normal_handoff = handoff.build_store_jobs

        def boundary_stores(output, req_states, sink):
            state = output.kv_connector_block_state
            handoffs = state.boundary_state_offloads if state else None
            if not handoffs:
                return
            caps = [
                (status, status.max_offload_tokens)
                for request_id in handoffs
                if (status := req_states.get(request_id)) is not None
            ]
            try:
                for status, _ in caps:
                    status.max_offload_tokens = None
                if exporting:
                    normal_handoff(output, req_states, sink)
                else:
                    # Stage recurrent state near the end of prefill while it is still resident.
                    aligned = prompt_boundary_candidates(scheduler, handoffs)
                    for request_id, entries in aligned.items():
                        status = req_states[request_id]
                        chunks = {
                            group.group_idx: group.tokens_per_chunk
                            for group in status.config.kv_group_configs
                        }
                        for group, block_id, boundary in entries:
                            if (block_id and boundary > 0 and boundary % chunks[group] == 0
                                    and boundary <= status.num_offloadable_tokens(status.req.num_tokens)):
                                key = status.register_boundary_key(group, boundary)
                                self.boundaries.setdefault(request_id, set()).add(key)
                    handoff._build_aligned_boundary_store_jobs(aligned, req_states, sink)
                for job_id in sink.jobs:
                    job = scheduler._job_statuses[job_id]
                    if job.req_id in req_states:
                        self.boundaries.setdefault(job.req_id, set()).update(job.keys)
            finally:
                for status, cap in caps:
                    status.max_offload_tokens = cap

        handoff.build_store_jobs = boundary_stores
        try:
            result = super().build_connector_meta(scheduler_output)
            if exporting:
                self.publish_active_paths()
            return result
        finally:
            handoff.build_store_jobs = normal_handoff
