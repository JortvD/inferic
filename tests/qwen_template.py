#!/usr/bin/env python3
"""Render synthetic gateway requests against the exact pinned Qwen template."""

import hashlib
import json
from pathlib import Path
import sys

from jinja2 import TemplateError, nodes
from jinja2.ext import Extension
from jinja2.sandbox import ImmutableSandboxedEnvironment


ROOT = Path(__file__).resolve().parents[1]


class Generation(Extension):
    """Keep the rendered text, with no assistant-token masks in this CPU test."""

    tags = {"generation"}

    def parse(self, parser):
        token = next(parser.stream)
        body = parser.parse_statements(("name:endgeneration",), drop_needle=True)
        return nodes.Scope(body).set_lineno(token.lineno)


def raise_exception(message):
    raise TemplateError(message)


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
            messages.append({"role": item["role"], "content": item["content"]})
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


def check(template, messages, ordered):
    prompt = template.render(messages=messages, tools=[], add_generation_prompt=True)
    if prompt.count("<|im_start|>system\n") != 1:
        raise AssertionError("Expected one system turn")
    positions = [prompt.index(fragment) for fragment in ordered]
    if positions != sorted(positions) or len(set(positions)) != len(positions):
        raise AssertionError("Rendered content lost its order")
    if not prompt.endswith("<|im_start|>assistant\n<think>\n"):
        raise AssertionError("Missing generation prompt")


def check_rejection(template, messages, expected):
    try:
        template.render(messages=messages, tools=[], add_generation_prompt=True)
    except TemplateError as error:
        if str(error) == expected:
            return
        raise
    raise AssertionError(f"Expected template rejection: {expected}")


def main():
    source = Path(sys.argv[1]).read_bytes()
    manifest = json.loads((ROOT / "crates/artifacts/qwen38-fp8-hub.json").read_text())
    pinned = next(artifact for artifact in manifest["files"] if artifact["path"] == "model/chat_template.jinja")
    if hashlib.sha256(source).hexdigest() != pinned["sha256"]:
        raise SystemExit("Qwen template does not match Inferic's pinned artifact.")
    env = ImmutableSandboxedEnvironment(extensions=[Generation])
    env.globals["raise_exception"] = raise_exception
    template = env.from_string(source.decode("utf-8"))
    requests = json.load(sys.stdin)
    check(template, responses_messages(requests["compacted_responses"]), [
        "Base fixture instructions", "Compacted fixture summary", "Continue the fixture",
        "<function=read>", "<tool_response>", "Retained tool result",
    ])
    check(template, chat_messages(requests["chat"]), [
        "Initial fixture rules", "Second fixture rule", "OpenCode fixture question",
        "<function=read>", "OpenCode retained result", "Resume OpenCode fixture",
    ])
    check(template, claude_messages(requests["claude_retry"]), [
        "Claude fixture instructions", "Claude fixture question", "Claude retry reminder",
        "<function=Read>", "Claude retained result", "Resume Claude fixture",
    ])
    system = {"role": "system", "content": "Fixture instructions"}
    user = {"role": "user", "content": "Fixture query"}
    check_rejection(template, [system], "No user query found in messages.")
    check_rejection(template, [system, user, system], "System message must be at the beginning.")


if __name__ == "__main__":
    main()
