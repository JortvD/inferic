# Third-party notices

## vLLM

The patches in `crates/worker/vllm-checkpoints.patch` and `crates/worker/vllm-startup.patch` modify [vLLM 0.34.0](https://github.com/vllm-project/vllm/tree/v0.34.0) for Inferic's checkpointing, Responses API handling, and startup instrumentation. The upstream copyright and [Apache License 2.0](licenses/vllm-Apache-2.0.txt) apply to the vLLM material.

## fastokens

Inferic bundles the fastokens 0.3.5 Linux AMD64 wheel in `crates/worker/vendor/`. The wheel includes its Apache License 2.0 and third-party notices under `fastokens-0.3.5.dist-info/licenses/`.
