#!/usr/bin/env python3
"""Render synthetic gateway requests with the exact pinned Qwen4 encoder."""

import hashlib
import json
from pathlib import Path
import sys
from types import ModuleType


ROOT = Path(__file__).resolve().parents[1]


def responses_messages(request):
    # Mirror the pinned converter for the fixture's supported input types.
    messages = [{"role": "system", "content": request["instructions"]}]
    for item in request["input"]:
        kind = item.get("type")
        if kind == "function_call":
            messages.append({"role": "assistant", "tool_calls": [{"function": {
                "name": item["name"], "arguments": json.loads(item["arguments"]),
            }}]})
        elif kind == "function_call_output":
            messages.append({"role": "tool", "content": item["output"]})
        elif kind in ("message", None):
            content = item["content"]
            if isinstance(content, list):
                content = [{"type": "text", "text": part["text"]} for part in content]
            messages.append({"role": item["role"], "content": content})
        else:
            raise AssertionError(f"Unexpected fixture item {kind}")
    return messages


def chat_messages(request):
    messages = request["messages"]
    for message in messages:
        for call in message.get("tool_calls", []):
            function = call["function"]
            function["arguments"] = json.loads(function["arguments"])
    return messages


def claude_messages(request):
    messages = [{"role": "system", "content": request["system"]}]
    for message in request["messages"]:
        content = message["content"]
        if isinstance(content, str):
            messages.append(message)
            continue
        text = []
        for block in content:
            if block["type"] == "tool_use":
                messages.append({"role": "assistant", "tool_calls": [{"function": {
                    "name": block["name"], "arguments": block["input"],
                }}]})
            elif block["type"] == "tool_result":
                messages.append({"role": "tool", "content": block["content"]})
            elif block["type"] == "text":
                text.append(block["text"])
            else:
                raise AssertionError(f"Unexpected fixture block {block['type']}")
        if text:
            messages.append({"role": message["role"], "content": "\n".join(text)})
    return messages


def check(encoder, messages, ordered):
    prompt = encoder.render_string(messages, add_generation_prompt=True)
    if prompt.count("<|im_start|>system\n") != 2:
        raise AssertionError("Expected the reasoning instruction and the fixture system turn")
    positions = [prompt.index(fragment) for fragment in ordered]
    if positions != sorted(positions) or len(set(positions)) != len(positions):
        raise AssertionError("Rendered content lost its order")
    if not prompt.endswith("<|im_start|>assistant\n<think>"):
        raise AssertionError("Missing generation prompt")


def main():
    source_path = Path(sys.argv[1])
    source = source_path.read_bytes()
    manifest = json.loads((ROOT / "crates/artifacts/qwen4-fp8-hub.json").read_text())
    pinned = next(artifact for artifact in manifest["files"]
                  if artifact["path"] == "model/encoding_qwen4.py")
    if hashlib.sha256(source).hexdigest() != pinned["sha256"]:
        raise SystemExit("Qwen4 encoder does not match Inferic's pinned artifact.")
    module = ModuleType("encoding_qwen4")
    sys.modules[module.__name__] = module
    exec(compile(source, source_path, "exec"), module.__dict__)
    encoder = module.Qwen4ChatEncoder(None)
    requests = json.load(sys.stdin)
    check(encoder, responses_messages(requests["compacted_responses"]), [
        "Base fixture instructions", "Compacted fixture summary", "Continue the fixture",
        "<function=read>", "<|im_start|>tool", "Retained tool result",
    ])
    check(encoder, chat_messages(requests["chat"]), [
        "Initial fixture rules", "Second fixture rule", "OpenCode fixture question",
        "<function=read>", "OpenCode retained result", "Resume OpenCode fixture",
    ])
    check(encoder, claude_messages(requests["claude_retry"]), [
        "Claude fixture instructions", "Claude fixture question", "Claude retry reminder",
        "<function=Read>", "Claude retained result", "Resume Claude fixture",
    ])


if __name__ == "__main__":
    main()
