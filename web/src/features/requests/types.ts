export interface RequestTiming {
  id: string;
  api_key_name: string | null;
  triggered_worker_start: boolean | null;
  started: number;
  first_output_ms: number | null;
  recovery_ms: number | null;
  recoveries: number;
  outcome: string | null;
  timing: NumericTiming | null;
}

interface NumericTiming {
  body_read_ms: number;
  admission_ms: number;
  gateway_queue_ms: number | null;
  worker_wait_ms: number | null;
  vllm_queue_ms: number | null;
  vllm_prefill_ms: number | null;
  first_model_token_ms: number | null;
  first_useful_output_ms: number | null;
  terminal_ms: number | null;
  prompt_tokens: number | null;
  cached_tokens: number | null;
  output_tokens: number;
  reasoning_tokens: number | null;
  decode_tokens_per_second: number | null;
  p95_stream_gap_ms: number | null;
  last_token_to_completion_ms: number | null;
}

export interface RequestPage {
  requests: RequestTiming[];
  page: number;
  total: number;
  snapshot: number;
}
