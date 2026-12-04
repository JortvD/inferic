import type { InferenceLimits } from "@/features/gateway/types";

import { codexCommand, shellQuote } from "./codexCommand";

function claudeOrigin(gateway: string) {
  return gateway.replace(/\/v1\/?$/, "");
}

function claudeCommand(gateway: string, key: string, limits: InferenceLimits) {
  return [
    "(",
    "  unset ANTHROPIC_API_KEY CLAUDE_CODE_USE_BEDROCK CLAUDE_CODE_USE_VERTEX CLAUDE_CODE_USE_FOUNDRY",
    `  export ANTHROPIC_BASE_URL=${shellQuote(claudeOrigin(gateway))} ANTHROPIC_AUTH_TOKEN=${shellQuote(key)}`,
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
    model: "inferic/inferic",
    providers: {
      inferic: {
        name: "Inferic",
        env: ["INFERIC_API_KEY"],
        package: "@opencode/ai/providers/openai-compatible",
        settings: { baseURL: gateway },
        models: {
          inferic: {
            name: "Qwen4-35B-A3B-FP8",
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
    "  opencode --standalone",
    ")",
  ].join("\n");
}

function outputLimit(limits: InferenceLimits) {
  return Math.min(32768, Math.floor(limits.context_window / 2));
}

export const clientCommands = [
  {
    id: "codex",
    name: "Codex",
    preview: () =>
      [
        "export INFERIC_API_KEY=<generated key>",
        "codex -m inferic \\",
        "  -c 'model_provider=\"inferic\"' …",
      ].join("\n"),
    command: codexCommand,
  },
  {
    id: "claude-code",
    name: "Claude Code",
    preview: (gateway) =>
      [
        `export ANTHROPIC_BASE_URL=${shellQuote(claudeOrigin(gateway))}`,
        "export ANTHROPIC_AUTH_TOKEN=<generated key>",
        "claude --model inferic",
      ].join("\n"),
    command: claudeCommand,
  },
  {
    id: "opencode",
    name: "OpenCode 2",
    preview: () =>
      [
        "export INFERIC_API_KEY=<generated key>",
        "export OPENCODE_CONFIG_CONTENT=…",
        "opencode --standalone",
      ].join("\n"),
    command: openCodeCommand,
  },
] satisfies {
  id: string;
  name: string;
  preview: (gateway: string) => string;
  command: (gateway: string, key: string, limits: InferenceLimits) => string;
}[];
