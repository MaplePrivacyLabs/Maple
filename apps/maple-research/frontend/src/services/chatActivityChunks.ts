import {
  chatReasoningStatus,
  chatToolCallStatus,
  chatToolIconKind,
  chatToolOutputStatus,
  chatToolParts,
  chatToolTitle,
  chatToolUrlCount,
  chatWebSearchStatus,
  estimateThinkingSeconds,
  formatChatToolArguments,
  type ChatActivityIconKind
} from "./chatToolPresentation";
import { toolKindFromName, type ToolActivityStatus, type ToolKind } from "./toolPresentation";

export type ActivityReasoningItemLike = {
  id: string;
  type: "reasoning";
  content?: ReadonlyArray<{ type: string; text?: string }>;
  status?: string;
};

export type ActivityToolCallItemLike = {
  id: string;
  type: "tool_call";
  call_id: string;
  name: string;
  arguments: string;
  status?: string;
};

export type ActivityToolOutputItemLike = {
  id: string;
  type: "tool_output";
  call_id: string;
  output: string;
  status?: string;
};

export type ActivityWebSearchItemLike = {
  id: string;
  type: "web_search_call";
  status?: string;
};

export type ActivityAssistantMessageItemLike = {
  id: string;
  type: "message";
  role?: string;
  content?: ReadonlyArray<unknown>;
  status?: string;
};

export type AssistantTimelineItemLike =
  | ActivityReasoningItemLike
  | ActivityToolCallItemLike
  | ActivityToolOutputItemLike
  | ActivityWebSearchItemLike
  | ActivityAssistantMessageItemLike
  | { id: string; type: string };

export type ChatActivityThinkingStep = {
  kind: "thinking";
  id: string;
  anchorIds: string[];
  icon: "thinking";
  content: string;
  isThinking: boolean;
  estimatedSeconds: number;
  status: ToolActivityStatus;
};

export type ChatActivityToolStep = {
  kind: "tool";
  id: string;
  anchorIds: string[];
  icon: ChatActivityIconKind;
  toolKind: ToolKind;
  toolName?: string;
  pageCount?: number;
  actionLabel: string;
  targetChip?: string;
  targetTooltip?: string;
  summaryText: string;
  title: string;
  status: ToolActivityStatus;
  input?: string;
  output?: string;
};

export type ChatActivityStep = ChatActivityThinkingStep | ChatActivityToolStep;

export type ChatActivityChunk = {
  kind: "activity";
  id: string;
  anchorIds: string[];
  steps: ChatActivityStep[];
  icons: ChatActivityIconKind[];
  isActive: boolean;
  hasError: boolean;
  hasIncomplete: boolean;
};

export type ChatAssistantSegment<TMessage> =
  | ChatActivityChunk
  | {
      kind: "message";
      id: string;
      message: TMessage;
    };

export type ChatActivityChunkSummary = {
  text: string;
  shimmer: boolean;
};

function isRenderableAssistantPart(part: unknown): boolean {
  if (!part || typeof part !== "object") return false;
  const candidate = part as { type?: unknown; text?: unknown; image_url?: unknown };
  if (
    (candidate.type === "input_text" ||
      candidate.type === "output_text" ||
      candidate.type === "text") &&
    typeof candidate.text === "string" &&
    candidate.text.length > 0
  ) {
    return true;
  }
  if (
    candidate.type === "input_image" &&
    typeof candidate.image_url === "string" &&
    candidate.image_url.length > 0
  ) {
    return true;
  }
  return false;
}

export function isVisibleAssistantMessage(item: ActivityAssistantMessageItemLike): boolean {
  if (item.role !== "assistant") return false;
  const hasRenderableContent =
    Array.isArray(item.content) && item.content.some(isRenderableAssistantPart);
  return hasRenderableContent || item.status === "in_progress" || item.status === "incomplete";
}

function finalizeChunk(steps: ChatActivityStep[], anchorIds: string[]): ChatActivityChunk {
  const icons: ChatActivityIconKind[] = [];
  let isActive = false;
  let hasError = false;
  let hasIncomplete = false;

  for (const step of steps) {
    if (!icons.includes(step.icon)) {
      icons.push(step.icon);
    }
    if (step.status === "active") isActive = true;
    if (step.status === "error") hasError = true;
    if (step.status === "incomplete") hasIncomplete = true;
  }

  return {
    kind: "activity",
    id: `activity-${steps[0].id}`,
    anchorIds,
    steps,
    icons,
    isActive,
    hasError,
    hasIncomplete
  };
}

function appendOutput(existing: string | undefined, next: string): string | undefined {
  const parts = [existing, next].filter((value): value is string => Boolean(value && value.length));
  return parts.length > 0 ? parts.join("\n\n") : undefined;
}

/**
 * Groups consecutive assistant thinking and tool items into collapsible activity
 * chunks while leaving visible assistant messages as top-level reply segments.
 * Mirrors Maple Work's turn chunking (`apps/maple-agent/app/src/ui/chat/turn.rs`).
 */
export function segmentAssistantItems<TItem extends AssistantTimelineItemLike>(
  items: readonly TItem[],
  toolCallsByCallId: ReadonlyMap<string, ActivityToolCallItemLike>,
  toolOutputsByCallId: ReadonlyMap<string, readonly ActivityToolOutputItemLike[]>
): ChatAssistantSegment<TItem>[] {
  const segments: ChatAssistantSegment<TItem>[] = [];
  let currentSteps: ChatActivityStep[] = [];
  let currentAnchorIds: string[] = [];
  let currentToolStepsByCallId = new Map<string, ChatActivityToolStep>();

  const flushChunk = () => {
    if (currentSteps.length === 0) return;
    segments.push(finalizeChunk(currentSteps, currentAnchorIds));
    currentSteps = [];
    currentAnchorIds = [];
    currentToolStepsByCallId = new Map();
  };

  for (const item of items) {
    if (item.type === "message") {
      const message = item as unknown as ActivityAssistantMessageItemLike;
      if (!isVisibleAssistantMessage(message)) {
        // Hidden/empty assistant messages do not break an activity chunk.
        continue;
      }
      flushChunk();
      segments.push({
        kind: "message",
        id: item.id,
        message: item
      });
      continue;
    }

    if (item.type === "reasoning") {
      const reasoning = item as unknown as ActivityReasoningItemLike;
      const text = (reasoning.content ?? [])
        .filter((contentItem) => contentItem.type === "reasoning_text")
        .map((contentItem) => contentItem.text ?? "")
        .join("");
      const status = chatReasoningStatus(reasoning.status);
      const isThinking = status === "active";
      const step: ChatActivityThinkingStep = {
        kind: "thinking",
        id: reasoning.id,
        anchorIds: [reasoning.id],
        icon: "thinking",
        content: text,
        isThinking,
        estimatedSeconds: estimateThinkingSeconds(text),
        status
      };
      currentSteps.push(step);
      currentAnchorIds.push(reasoning.id);
      continue;
    }

    if (item.type === "tool_call") {
      const toolCall = item as unknown as ActivityToolCallItemLike;
      const relatedOutputs = toolOutputsByCallId.get(toolCall.call_id) ?? [];
      const parts = chatToolParts(toolCall.name, toolCall.arguments);
      const formattedInput = formatChatToolArguments(toolCall.arguments);
      const step: ChatActivityToolStep = {
        kind: "tool",
        id: toolCall.id,
        anchorIds: [toolCall.id],
        icon: chatToolIconKind(toolCall.name),
        toolKind: toolKindFromName(toolCall.name),
        toolName: toolCall.name,
        ...(toolCall.name === "open_url" || toolCall.name === "open_urls"
          ? { pageCount: chatToolUrlCount(toolCall.name, toolCall.arguments) }
          : {}),
        actionLabel: parts.actionLabel,
        targetChip: parts.targetChip,
        targetTooltip: parts.targetTooltip,
        summaryText: parts.summaryText,
        title: chatToolTitle(toolCall.name, toolCall.arguments),
        status: chatToolCallStatus(toolCall.status, relatedOutputs),
        ...(formattedInput.trim() ? { input: formattedInput } : {})
      };
      currentSteps.push(step);
      currentAnchorIds.push(toolCall.id);
      currentToolStepsByCallId.set(toolCall.call_id, step);
      continue;
    }

    if (item.type === "tool_output") {
      const toolOutput = item as unknown as ActivityToolOutputItemLike;
      const existingStep = currentToolStepsByCallId.get(toolOutput.call_id);
      if (existingStep) {
        existingStep.anchorIds.push(toolOutput.id);
        existingStep.output = appendOutput(existingStep.output, toolOutput.output || "");
        currentAnchorIds.push(toolOutput.id);
        continue;
      }

      const relatedCall = toolCallsByCallId.get(toolOutput.call_id);
      const parts = relatedCall
        ? chatToolParts(relatedCall.name, relatedCall.arguments)
        : { actionLabel: "Tool result", summaryText: "Tool result" };
      const step: ChatActivityToolStep = {
        kind: "tool",
        id: toolOutput.id,
        anchorIds: [toolOutput.id],
        icon: relatedCall ? chatToolIconKind(relatedCall.name) : "generic",
        toolKind: relatedCall ? toolKindFromName(relatedCall.name) : "generic",
        toolName: relatedCall?.name,
        ...(relatedCall && (relatedCall.name === "open_url" || relatedCall.name === "open_urls")
          ? { pageCount: chatToolUrlCount(relatedCall.name, relatedCall.arguments) }
          : {}),
        actionLabel: parts.actionLabel,
        targetChip: parts.targetChip,
        targetTooltip: parts.targetTooltip,
        summaryText: parts.summaryText,
        title: relatedCall ? chatToolTitle(relatedCall.name, relatedCall.arguments) : "Tool result",
        status: chatToolOutputStatus(toolOutput.status),
        ...(toolOutput.output ? { output: toolOutput.output } : {})
      };
      currentSteps.push(step);
      currentAnchorIds.push(toolOutput.id);
      continue;
    }

    if (item.type === "web_search_call") {
      const webSearch = item as unknown as ActivityWebSearchItemLike;
      const step: ChatActivityToolStep = {
        kind: "tool",
        id: webSearch.id,
        anchorIds: [webSearch.id],
        icon: "search",
        toolKind: "web",
        toolName: "web_search",
        actionLabel: "Web search",
        summaryText: "Web search",
        title: "Web Search",
        status: chatWebSearchStatus(webSearch.status)
      };
      currentSteps.push(step);
      currentAnchorIds.push(webSearch.id);
    }
  }

  flushChunk();
  return segments;
}

export function summarizeActivityChunk(chunk: ChatActivityChunk): ChatActivityChunkSummary {
  if (chunk.isActive) {
    let activeStep: ChatActivityStep | undefined;
    for (let i = chunk.steps.length - 1; i >= 0; i--) {
      if (chunk.steps[i].status === "active") {
        activeStep = chunk.steps[i];
        break;
      }
    }
    const current = activeStep ?? chunk.steps[chunk.steps.length - 1];
    if (current?.kind === "thinking") {
      return { text: "Thinking", shimmer: true };
    }
    if (current?.kind === "tool") {
      return { text: current.summaryText, shimmer: false };
    }
    return { text: "Working", shimmer: true };
  }

  const toolSteps = chunk.steps.filter(
    (step): step is ChatActivityToolStep => step.kind === "tool"
  );
  const thinkingSteps = chunk.steps.filter(
    (step): step is ChatActivityThinkingStep => step.kind === "thinking"
  );

  if (toolSteps.length === 0) {
    const totalSeconds = thinkingSteps.reduce((sum, step) => sum + step.estimatedSeconds, 0);
    return {
      text: `Thought for ${totalSeconds}s`,
      shimmer: false
    };
  }

  if (toolSteps.length === 1) {
    return {
      text: toolSteps[0].summaryText,
      shimmer: false
    };
  }

  let searches = 0;
  let pages = 0;
  let images = 0;
  let other = 0;

  for (const step of toolSteps) {
    if (step.toolName === "web_search" || step.icon === "search") {
      searches += 1;
    } else if (step.toolName === "open_url" || step.toolName === "open_urls") {
      pages += step.pageCount ?? 1;
    } else if (step.toolName === "read_image" || step.icon === "image") {
      images += 1;
    } else {
      other += 1;
    }
  }

  const parts: string[] = [];
  if (searches > 0) parts.push(`${searches} ${searches === 1 ? "search" : "searches"}`);
  if (pages > 0) parts.push(`${pages} ${pages === 1 ? "page" : "pages"}`);
  if (images > 0) parts.push(`${images} ${images === 1 ? "image" : "images"}`);
  if (other > 0) parts.push(`${other} ${other === 1 ? "tool" : "tools"}`);

  return {
    text: parts.join(" · "),
    shimmer: false
  };
}
