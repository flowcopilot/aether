// Limits the tools that an Aether task may call. A remote task must not reach
// the owner's other tools. This is the second guard, after the dedicated
// agent and its tool profile (research/openclaw-integration.md, Security).
import { CHANNEL_ID } from "./inbound.ts";

interface ToolCallInput {
  sessionKey?: string;
  channel?: string;
  toolName: string;
  allowedTools: readonly string[];
}

type ToolDecision = { block: false } | { block: true; reason: string };

export function decideToolCall(input: ToolCallInput): ToolDecision {
  // The agent ID is not a channel. Our route is
  // agent:<agent>:aether:<account>:direct:<task>.
  const [scope, agent, channel, account, kind, task] = input.sessionKey?.split(":") ?? [];
  const aetherRoute = scope === "agent" && Boolean(agent) && channel === CHANNEL_ID &&
    Boolean(account) && kind === "direct" && Boolean(task);
  const inAether = input.channel === CHANNEL_ID || aetherRoute;
  const knownSource = Boolean(input.channel?.trim()) ||
    (scope === "agent" && Boolean(agent) && Boolean(channel));
  // Names match exactly. A glob would let a new tool slip past the list.
  if (knownSource && (!inAether || input.allowedTools.includes(input.toolName))) {
    return { block: false };
  }
  return { block: true, reason: "This tool is not allowed for Aether tasks." };
}
