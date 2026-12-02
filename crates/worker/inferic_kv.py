"""Allow vLLM's native hybrid cache transfers during a worker handoff."""

from pathlib import Path

from vllm.distributed.kv_transfer.kv_connector.v1.offloading_connector import (
    OffloadingConnector,
)

NOTICE = Path("/inferic-kv/export")


def prompt_boundary_stores(scheduler, handoffs):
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
    return scheduler._build_aligned_boundary_store_jobs(selected)


class InfericOffloadingConnector(OffloadingConnector):
    def build_connector_meta(self, scheduler_output):
        scheduler = self.connector_scheduler
        exporting = NOTICE.exists()
        # Give a small number of active sequences a wider burst while bounding
        # the aggregate GPU-to-CPU work on a busy engine.
        step_budget = max(256, min(8192, 16384 // max(1, len(scheduler._req_status))))
        for status in scheduler._req_status.values():
            attention = (
                (group.next_stored_chunk_idx * config.tokens_per_chunk, config.tokens_per_chunk)
                for group, config in zip(status.group_states, status.config.kv_group_configs)
                if not config.requires_cow_source
            )
            status.max_offload_tokens = 0
            if exporting:
                status.max_offload_tokens = min(
                    (stored + max(chunk, step_budget) for stored, chunk in attention),
                    default=step_budget,
                )

        # Recurrent state handoffs arrive only when vLLM computes a boundary.
        # Capture those at their actual positions while attention catches up.
        partial_stores = scheduler._build_partial_tail_store_jobs

        def boundary_stores(output):
            state = output.kv_connector_block_state
            handoffs = state.boundary_state_offloads if state else None
            if not handoffs:
                return {}
            caps = [
                (status, status.max_offload_tokens)
                for request_id in handoffs
                if (status := scheduler._req_status.get(request_id)) is not None
            ]
            try:
                for status, _ in caps:
                    status.max_offload_tokens = None
                if exporting:
                    return partial_stores(output)
                return prompt_boundary_stores(scheduler, handoffs)
            finally:
                for status, cap in caps:
                    status.max_offload_tokens = cap

        scheduler._build_partial_tail_store_jobs = boundary_stores
        try:
            return super().build_connector_meta(scheduler_output)
        finally:
            scheduler._build_partial_tail_store_jobs = partial_stores
