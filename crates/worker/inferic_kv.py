"""Use vLLM's hybrid cache transfers for active handoffs and completed sessions."""

import json
from collections import OrderedDict, deque
from copy import copy
from dataclasses import replace
from pathlib import Path

from vllm.distributed.kv_transfer.kv_connector.v1.offloading_connector import (
    OffloadingConnector,
)
from vllm.distributed.kv_transfer.kv_connector.v1.offloading.scheduler import (
    _RequestTokens,
    _StoreJobSink,
    _create_req_context,
)
from vllm.v1.core.kv_cache_utils import make_block_hash_with_group_id, resolve_block_hashes
from vllm.v1.kv_offload.base import StoreTrigger
from vllm.v1.request import RequestStatus

NOTICE = Path("/inferic-kv/export")
SNAPSHOTS_DONE = NOTICE.with_name("sessions.done")
BLOCKS = NOTICE.with_name("blocks")
SESSION_PREFIX = "inferic-session-"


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
        self.recent = OrderedDict()
        self.boundaries = {}
        self.snapshots = deque()
        self.snapshot_in_progress = False
        if self.connector_scheduler is not None:
            scheduler = self.scheduler
            mapper = scheduler.manager.secondary_tiers[0].file_mapper
            groups_path = Path(mapper.get_config_file_path()).with_name("inferic-groups.json")
            pending = groups_path.with_suffix(".partial")
            pending.write_text(json.dumps([
                group.group_idx for group in scheduler.config.kv_group_configs
            ]))
            pending.replace(groups_path)

    @staticmethod
    def _session(request):
        salt = request.cache_salt or ""
        if salt.startswith(SESSION_PREFIX) and len(salt) == len(SESSION_PREFIX) + 64:
            return salt[len(SESSION_PREFIX):]
        return None

    def request_finished_all_groups(self, request, block_ids):
        result = super().request_finished_all_groups(request, block_ids)
        status = self.scheduler._req_status.get(request.request_id)
        recurrent = self.boundaries.pop(request.request_id, set())
        session = self._session(request)
        if session and status and request.status in (
            RequestStatus.FINISHED_STOPPED, RequestStatus.FINISHED_LENGTH_CAPPED,
        ):
            if not recurrent and session in self.recent:
                recurrent = self.recent[session][1]
            saved = copy(status)
            saved.group_states = tuple(
                replace(
                    state,
                    block_ids=list(block_ids[group.group_idx]),
                    offload_keys=list(state.offload_keys),
                )
                for group, state in zip(status.config.kv_group_configs, status.group_states)
            )
            saved.transfer_jobs = set()
            saved.finished_signaled = False
            self.recent[session] = (saved, recurrent)
            self.recent.move_to_end(session)
            while len(self.recent) > 2:
                self.recent.popitem(last=False)
        return result

    def start_session_snapshots(self, block_pool):
        SNAPSHOTS_DONE.unlink(missing_ok=True)
        scheduler = self.scheduler
        mapper = scheduler.manager.secondary_tiers[0].file_mapper
        candidates = []
        for session, (status, recurrent) in reversed(self.recent.items()):
            status.req = copy(status.req)
            status.req.request_id = f"inferic-snapshot-{session}"
            status.req_context = _create_req_context(status.req, scheduler)
            status.req_context.set_state(_RequestTokens(
                status.req.num_computed_tokens,
                status.req.num_in_flight_tokens,
                status.req.num_prompt_tokens,
                status.req.num_tokens,
            ))
            for state in status.group_states:
                state.offload_keys.clear()
            status.update_offload_keys()
            recurrent = set(recurrent)
            boundaries = []
            attention = []
            for group, state in zip(status.config.kv_group_configs, status.group_states):
                if not group.requires_cow_source:
                    attention.extend(mapper.get_file_name(key) for key in state.offload_keys)
                    continue
                limit = min(status.req.num_computed_tokens, status.req.num_tokens - 1)
                end = min(limit // group.tokens_per_block, len(state.block_ids))
                for idx in reversed(range(end)):
                    boundary = (idx + 1) * group.tokens_per_block
                    if boundary % group.tokens_per_chunk:
                        continue
                    if self._resident(status.req, group, state, block_pool, idx):
                        key = status.register_boundary_key(group.group_idx, boundary)
                        recurrent.add(key)
                        boundaries.append((group.group_idx, idx, boundary))
                        break
            needs_recurrent = any(
                group.requires_cow_source for group in status.config.kv_group_configs
            )
            if not attention or (needs_recurrent and not recurrent):
                continue
            paths = [mapper.get_file_name(key) for key in sorted(recurrent)] + attention
            self.snapshots.append((status, block_pool, 0, boundaries))
            candidates.append({
                "session": session,
                "paths": [str(Path(path).relative_to(BLOCKS)) for path in dict.fromkeys(paths)],
            })
        self.recent.clear()
        self.snapshot_in_progress = bool(candidates)
        return candidates

    def has_pending_push_work(self):
        pending = super().has_pending_push_work()
        if self.snapshot_in_progress and not pending and not self.snapshots:
            SNAPSHOTS_DONE.touch()
            self.snapshot_in_progress = False
        return pending or bool(self.snapshots)

    def _store_session_step(self, output, sink, compute, normal_store, handoff):
        if not self.snapshots or output.num_scheduled_tokens:
            return
        scheduler = self.scheduler
        status, pool, previous, boundaries = self.snapshots[0]
        request = status.req
        req_id = request.request_id
        if status.transfer_jobs:
            return
        if req_id not in scheduler._req_status:
            status.offloading_context = scheduler.manager.on_new_request(status.req_context)
            scheduler._req_status[req_id] = status
        limit = min(request.num_computed_tokens, max(request.num_prompt_tokens, request.num_tokens - 1))
        if previous >= limit:
            scheduler.manager.on_request_finished(status.req_context)
            scheduler._remove_request(req_id)
            self.snapshots.popleft()
            return
        if boundaries and handoff is not None:
            groups = {
                group.group_idx: (group, state)
                for group, state in zip(status.config.kv_group_configs, status.group_states)
            }
            entries = []
            for group_id, idx, boundary in boundaries:
                group, state = groups[group_id]
                if self._resident(request, group, state, pool, idx):
                    entries.append((group_id, state.block_ids[idx], boundary))
            status.max_offload_tokens = None
            boundary_sink = _StoreJobSink(scheduler, StoreTrigger.ON_HANDOFF)
            handoff._build_aligned_boundary_store_jobs(
                {req_id: entries}, scheduler._req_status, boundary_sink
            )
            sink.jobs.update(boundary_sink.jobs)
        cap = min(previous + 4096, limit)
        status.max_offload_tokens = cap
        for group, state, next_chunk in zip(
            status.config.kv_group_configs, status.group_states, compute._next_idxs(status)
        ):
            if group.requires_cow_source:
                continue
            start = next_chunk * status.config.blocks_per_chunk
            end = min(cap // group.tokens_per_block, len(state.block_ids))
            for idx in range(start, end):
                if not self._resident(request, group, state, pool, idx):
                    state.block_ids[idx] = 0
        # Native store jobs fence their source blocks until the copy completes.
        work = replace(output, num_scheduled_tokens={}, finished_req_ids={req_id})
        normal_store(work, scheduler._req_status, sink)
        self.snapshots[0] = (status, pool, cap, [])

    @staticmethod
    def _resident(request, group, state, pool, idx):
        hashes = resolve_block_hashes(request.block_hashes, pool.hash_block_size, group.tokens_per_block)
        if idx >= len(hashes) or not state.block_ids[idx]:
            return False
        expected = make_block_hash_with_group_id(hashes[idx], group.group_idx)
        return pool.cached_block_hash_to_block.contain(expected, state.block_ids[idx])

    def reset_cache(self):
        self.recent.clear()
        self.boundaries.clear()
        self.snapshots.clear()
        return super().reset_cache()

    def build_connector_meta(self, scheduler_output):
        scheduler = self.scheduler
        compute = scheduler._store_handlers[StoreTrigger.ON_COMPUTE]
        handoff = scheduler._store_handlers.get(StoreTrigger.ON_HANDOFF)
        normal_store = compute.build_store_jobs
        exporting = NOTICE.exists()
        # Give a small number of active sequences a wider burst while bounding
        # the aggregate GPU-to-CPU work on a busy engine.
        step_budget = max(256, min(8192, 16384 // max(1, len(scheduler._req_status))))
        for status in scheduler._req_status.values():
            if status.req.request_id.startswith("inferic-snapshot-"):
                continue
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

        def store_jobs(output, req_states, sink):
            normal_store(output, req_states, sink)
            self._store_session_step(output, sink, compute, normal_store, handoff)

        compute.build_store_jobs = store_jobs
        if handoff is None:
            try:
                return super().build_connector_meta(scheduler_output)
            finally:
                compute.build_store_jobs = normal_store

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
                    aligned = prompt_boundary_candidates(scheduler, handoffs)
                    for req_id, entries in aligned.items():
                        status = req_states[req_id]
                        if self._session(status.req):
                            groups = {
                                group.group_idx: group.tokens_per_chunk
                                for group in status.config.kv_group_configs
                            }
                            for group, block_id, boundary in entries:
                                if (block_id and boundary > 0 and boundary % groups[group] == 0
                                        and boundary <= status.num_offloadable_tokens(status.req.num_tokens)):
                                    key = status.register_boundary_key(group, boundary)
                                    self.boundaries.setdefault(req_id, set()).add(key)
                    handoff._build_aligned_boundary_store_jobs(aligned, req_states, sink)
                for job_id in sink.jobs:
                    job = scheduler._job_statuses[job_id]
                    status = req_states.get(job.req_id)
                    if status and self._session(status.req):
                        self.boundaries.setdefault(job.req_id, set()).update(job.keys)
            finally:
                for status, cap in caps:
                    status.max_offload_tokens = cap

        handoff.build_store_jobs = boundary_stores
        try:
            return super().build_connector_meta(scheduler_output)
        finally:
            handoff.build_store_jobs = normal_handoff
            compute.build_store_jobs = normal_store
