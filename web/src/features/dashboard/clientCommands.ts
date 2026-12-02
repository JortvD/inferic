import type { InferenceLimits } from "@/features/gateway/types";

import { codexCommand, shellQuote } from "./codexCommand";

function claudeCommand(gateway: string, key: string, limits: InferenceLimits) {
  const origin = gateway.replace(/\/v1\/?$/, "");
  return [
    "(",
    "  unset ANTHROPIC_API_KEY CLAUDE_CODE_USE_BEDROCK CLAUDE_CODE_USE_VERTEX CLAUDE_CODE_USE_FOUNDRY",
    `  export ANTHROPIC_BASE_URL=${shellQuote(origin)} ANTHROPIC_AUTH_TOKEN=${shellQuote(key)}`,
    "  export ANTHROPIC_DEFAULT_OPUS_MODEL=inferic ANTHROPIC_DEFAULT_SONNET_MODEL=inferic",
    "  export ANTHROPIC_DEFAULT_HAIKU_MODEL=inferic CLAUDE_CODE_SUBAGENT_MODEL=inferic",
    "  export CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1",
    `  export CLAUDE_CODE_MAX_CONTEXT_TOKENS=${limits.context_window} CLAUDE_CODE_MAX_OUTPUT_TOKENS=${outputLimit(limits)}`,
    "  claude --model inferic",
    ")",
  ].join("\n");
}

function openCodeCommand(gateway: string, key: string, limits: InferenceLimits) {
  const config = {
    providers: {
      inferic: {
        name: "Inferic",
        env: ["INFERIC_API_KEY"],
        package: "@opencode/ai/providers/openai-compatible",
        settings: { baseURL: gateway },
        models: {
          inferic: {
            name: "Qwen3.8-27B-FP8",
            capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
            limit: {
              context: limits.context_window,
              output: outputLimit(limits),
            },
          },
        },
      },
    },
    small_model: "inferic/inferic",
  };
  return [
    "(",
    `  export INFERIC_API_KEY=${shellQuote(key)}`,
    `  export OPENCODE_CONFIG_CONTENT=${shellQuote(JSON.stringify(config))}`,
    "  opencode --model inferic/inferic",
    ")",
  ].join("\n");
}

function outputLimit(limits: InferenceLimits) {
  return Math.min(32768, Math.floor(limits.context_window / 2));
}

export const clientCommands = [
  { id: "codex", name: "Codex", preview: "codex -m inferic …", command: codexCommand },
  { id: "claude-code", name: "Claude Code", preview: "claude --model inferic", command: claudeCommand },
  { id: "opencode", name: "OpenCode", preview: "opencode --model inferic/inferic", command: openCodeCommand },
] satisfies {
  id: string;
  name: string;
  preview: string;
  command: (gateway: string, key: string, limits: InferenceLimits) => string;
}[];
