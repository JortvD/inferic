const primary = ["response_id", "started_from", "started_to", "status", "key", "recovered"];

export const advanced = [
  "worker",
  "trigger",
  "waited_for_launch",
  "min_first_output_ms",
  "min_worker_wait_ms",
  "min_attempts",
];

export const filterNames = [...primary, ...advanced];
