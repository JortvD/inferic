export const phases = [
  ["prepare_bucket", "Prepare Object Storage", "Create or reuse the private bucket."],
  ["check_release", "Check for an existing release", "Read the manifest for the pinned model revision."],
  ["plan_vm", "Select the staging VM", "Choose a CPU preset, image, and network."],
  ["start_vm", "Provision the staging VM", "Submit the temporary CPU VM and disk to Nebius."],
  ["boot_vm", "Boot the staging VM", "Wait for the guest to request the Inferic worker binary."],
  ["connect_worker", "Connect the staging worker", "Wait for the worker to open its control connection."],
  [
    "prepare_workspace",
    "Prepare the worker workspace",
    "Create the local staging directory and initialize the storage client.",
  ],
  [
    "inspect_model",
    "Inspect the model snapshot",
    "Read the pinned Hugging Face revision and inventory its files.",
  ],
  [
    "download_model",
    "Download and verify model files",
    "Write model files to the temporary disk and check their digests as they finish.",
  ],
  [
    "upload_artifacts",
    "Copy model files to Object Storage",
    "Upload the weights, tokenizer, and configuration. Reuse matching files already in the bucket.",
  ],
  ["publish_manifest", "Publish the release manifest", "Write the verified file inventory for GPU workers."],
  ["verify_release", "Verify the release", "Read the manifest back from Object Storage."],
  ["release_vm", "Release the staging VM", "Delete the temporary VM and its boot disk."],
] as const;

type Step = (typeof phases)[number][0];

export interface Transfer {
  bytes: number;
  total_bytes: number;
  files: number;
  total_files: number;
  verified_bytes?: number;
  reused_bytes?: number;
  reused_files?: number;
}

interface StagingPhase {
  step: Step;
  transfer: Transfer | null;
  started_at: number;
  finished_at: number | null;
  failed: boolean;
}

export interface StagingStatus {
  step: Step | "prepare_runtime" | "ready";
  transfer: Transfer | null;
  started_at: number;
  updated_at: number;
  failure: string | null;
  phases?: StagingPhase[];
  disk_gib?: number | null;
  cpu_preset?: string | null;
}
