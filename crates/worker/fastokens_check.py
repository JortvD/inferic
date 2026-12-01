"""Verify the pinned tokenizer on allowlisted fixtures without emitting token IDs."""

import json
import sys
import time
import zipfile
from importlib.metadata import version

from PIL import Image
from transformers import AutoProcessor, AutoTokenizer

with zipfile.ZipFile(sys.argv[1]) as wheel:
    wheel.extractall("/extension")
sys.path.insert(0, "/extension")

CASES = {
    "text": "Describe how this repository builds.",
    "code_whitespace": "\n\tdef main():\n    return  42\n",
    "unicode": " café e\u0301 日本語 👩‍💻 العربية\r\n",
    "tool_arguments": '{"path":"src/🧪.rs","start":3,"text":"\\t\\n\\""}',
}
IMAGE = Image.new("RGB", (64, 64), (115, 37, 20))
MESSAGES = [{"role": "user", "content": [
    {"type": "image"}, {"type": "text", "text": "Inspect the screenshot."},
]}]


def measure():
    tokenizer = AutoTokenizer.from_pretrained("/model", local_files_only=True)
    processor = AutoProcessor.from_pretrained("/model", local_files_only=True)
    rendered = processor.apply_chat_template(MESSAGES, tokenize=False, add_generation_prompt=True)
    fixtures = {name: tokenizer.encode(text) for name, text in CASES.items()}
    fixtures["multimodal"] = processor(text=[rendered], images=[IMAGE])["input_ids"]
    batch = list(CASES.values()) * 32
    tokenizer(batch)
    started = time.perf_counter_ns()
    for _ in range(20):
        tokenizer(batch)
    return fixtures, (time.perf_counter_ns() - started) / 1e6, type(tokenizer.backend_tokenizer).__module__


reference, reference_ms, original_backend = measure()
from vllm.tokenizers.fastokens import apply_fastokens_patch

apply_fastokens_patch()
accelerated, accelerated_ms, backend = measure()
checks = {name: reference[name] == accelerated[name] for name in reference}
print("INFERIC_FASTOKENS " + json.dumps({
    "version": version("fastokens"),
    "parity": checks,
    "baseline_batch_total_ms": reference_ms,
    "fastokens_batch_total_ms": accelerated_ms,
    "strings_per_batch": len(CASES) * 32,
    "batches": 20,
    "backend": backend,
    "active": backend != original_backend and "fastokens" in backend,
}))
