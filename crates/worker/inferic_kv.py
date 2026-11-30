"""Allow vLLM's native hybrid cache transfers during a worker handoff."""

from pathlib import Path

from vllm.distributed.kv_transfer.kv_connector.v1.offloading_connector import (
    OffloadingConnector,
)

NOTICE = Path("/inferic-kv/export")


class InfericOffloadingConnector(OffloadingConnector):
    def build_connector_meta(self, scheduler_output):
        scheduler = self.connector_scheduler
        exporting = NOTICE.exists()
        for status in scheduler._req_status.values():
            attention = (
                group.next_stored_chunk_idx * config.tokens_per_chunk
                for group, config in zip(status.group_states, status.config.kv_group_configs)
                if not config.requires_cow_source
            )
            # Bound each attention transfer so the CPU tier can drain to disk.
            status.max_offload_tokens = min(attention, default=0) + 2048 if exporting else 0

        # Recurrent state handoffs arrive only when vLLM computes a boundary.
        # Capture those at their actual positions while attention catches up.
        partial_stores = scheduler._build_partial_tail_store_jobs

        def boundary_stores(output):
            if not exporting:
                return {}
            caps = [(state, state.max_offload_tokens) for state in scheduler._req_status.values()]
            try:
                for state, _ in caps:
                    state.max_offload_tokens = None
                return partial_stores(output)
            finally:
                for state, cap in caps:
                    state.max_offload_tokens = cap

        scheduler._build_partial_tail_store_jobs = boundary_stores
        try:
            return super().build_connector_meta(scheduler_output)
        finally:
            scheduler._build_partial_tail_store_jobs = partial_stores
