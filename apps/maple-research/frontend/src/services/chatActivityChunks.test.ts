import { describe, expect, test } from "bun:test";
import {
  segmentAssistantItems,
  summarizeActivityChunk,
  type ActivityToolCallItemLike,
  type ActivityToolOutputItemLike,
  type AssistantTimelineItemLike
} from "./chatActivityChunks";

function mapsFor(items: readonly AssistantTimelineItemLike[]) {
  const calls = new Map<string, ActivityToolCallItemLike>();
  const outputs = new Map<string, ActivityToolOutputItemLike[]>();
  for (const item of items) {
    if (item.type === "tool_call") {
      const call = item as ActivityToolCallItemLike;
      calls.set(call.call_id, call);
    } else if (item.type === "tool_output") {
      const output = item as ActivityToolOutputItemLike;
      const list = outputs.get(output.call_id) ?? [];
      list.push(output);
      outputs.set(output.call_id, list);
    }
  }
  return { calls, outputs };
}

describe("segmentAssistantItems", () => {
  test("groups alternating reasoning and tool calls into a single chunk and preserves all anchor IDs", () => {
    const items: AssistantTimelineItemLike[] = [
      {
        id: "r1",
        type: "reasoning",
        status: "completed",
        content: [{ type: "reasoning_text", text: "Need to inspect the repo." }]
      },
      {
        id: "tc1",
        type: "tool_call",
        call_id: "call-1",
        name: "open_url",
        arguments: '{"url":"https://github.com/MaplePrivacyLabs/Maple"}',
        status: "completed"
      },
      {
        id: "to1",
        type: "tool_output",
        call_id: "call-1",
        output: "Repo page content",
        status: "completed"
      },
      {
        id: "r2",
        type: "reasoning",
        status: "completed",
        content: [{ type: "reasoning_text", text: "Now search for ThinkingBlock." }]
      },
      {
        id: "tc2",
        type: "tool_call",
        call_id: "call-2",
        name: "web_search",
        arguments: '{"query":"ThinkingBlock"}',
        status: "completed"
      },
      {
        id: "to2",
        type: "tool_output",
        call_id: "call-2",
        output: "Search results",
        status: "completed"
      },
      {
        id: "m1",
        type: "message",
        role: "assistant",
        content: [{ type: "output_text", text: "Here is what I found." }],
        status: "completed"
      }
    ];

    const { calls, outputs } = mapsFor(items);
    const segments = segmentAssistantItems(items, calls, outputs);

    expect(segments).toHaveLength(2);
    expect(segments[0].kind).toBe("activity");
    expect(segments[1].kind).toBe("message");

    if (segments[0].kind !== "activity") throw new Error("expected activity chunk");
    expect(segments[0].id).toBe("activity-r1");
    expect(segments[0].anchorIds).toEqual(["r1", "tc1", "to1", "r2", "tc2", "to2"]);
    expect(segments[0].steps).toHaveLength(4);
    expect(segments[0].icons).toEqual(["thinking", "web", "search"]);
    expect(segments[0].isActive).toBe(false);
    expect(segments[0].hasError).toBe(false);
    expect(summarizeActivityChunk(segments[0])).toEqual({
      text: "1 search · 1 page",
      shimmer: false
    });
  });

  test("folds parallel tool outputs into their matching tool calls within the same chunk", () => {
    const items: AssistantTimelineItemLike[] = [
      {
        id: "tc1",
        type: "tool_call",
        call_id: "c1",
        name: "web_search",
        arguments: '{"query":"first"}',
        status: "completed"
      },
      {
        id: "tc2",
        type: "tool_call",
        call_id: "c2",
        name: "web_search",
        arguments: '{"query":"second"}',
        status: "completed"
      },
      {
        id: "to1",
        type: "tool_output",
        call_id: "c1",
        output: "result 1",
        status: "completed"
      },
      {
        id: "to2",
        type: "tool_output",
        call_id: "c2",
        output: "result 2",
        status: "completed"
      }
    ];

    const { calls, outputs } = mapsFor(items);
    const segments = segmentAssistantItems(items, calls, outputs);

    expect(segments).toHaveLength(1);
    const chunk = segments[0];
    if (chunk.kind !== "activity") throw new Error("expected activity chunk");
    expect(chunk.steps).toHaveLength(2);
    expect(chunk.anchorIds).toEqual(["tc1", "tc2", "to1", "to2"]);
    expect(chunk.steps[0].kind === "tool" && chunk.steps[0].output).toBe("result 1");
    expect(chunk.steps[1].kind === "tool" && chunk.steps[1].output).toBe("result 2");
    expect(summarizeActivityChunk(chunk)).toEqual({
      text: "2 searches",
      shimmer: false
    });
  });

  test("splits activity chunks across visible messages but not empty assistant placeholders", () => {
    const items: AssistantTimelineItemLike[] = [
      {
        id: "r1",
        type: "reasoning",
        status: "completed",
        content: [{ type: "reasoning_text", text: "Step 1" }]
      },
      { id: "empty-msg", type: "message", role: "assistant", content: [], status: "completed" },
      {
        id: "tc1",
        type: "tool_call",
        call_id: "c1",
        name: "open_url",
        arguments: '{"url":"https://trymaple.ai"}',
        status: "completed"
      },
      { id: "to1", type: "tool_output", call_id: "c1", output: "ok", status: "completed" },
      {
        id: "m1",
        type: "message",
        role: "assistant",
        content: [{ type: "output_text", text: "Intermediate update" }],
        status: "completed"
      },
      { id: "ws1", type: "web_search_call", status: "searching" }
    ];

    const { calls, outputs } = mapsFor(items);
    const segments = segmentAssistantItems(items, calls, outputs);

    expect(segments.map((segment) => segment.kind)).toEqual(["activity", "message", "activity"]);
    if (segments[0].kind !== "activity" || segments[2].kind !== "activity") {
      throw new Error("expected activity chunks");
    }
    expect(segments[0].steps).toHaveLength(2);
    expect(summarizeActivityChunk(segments[0])).toEqual({
      text: "Open URL: trymaple.ai",
      shimmer: false
    });
    expect(segments[2].isActive).toBe(true);
    expect(summarizeActivityChunk(segments[2])).toEqual({
      text: "Web search",
      shimmer: false
    });
  });

  test("reports live thinking shimmer while the latest step is streaming reasoning", () => {
    const items: AssistantTimelineItemLike[] = [
      {
        id: "tc1",
        type: "tool_call",
        call_id: "c1",
        name: "web_search",
        arguments: '{"query":"maple"}',
        status: "completed"
      },
      { id: "to1", type: "tool_output", call_id: "c1", output: "done", status: "completed" },
      {
        id: "r2",
        type: "reasoning",
        status: "streaming",
        content: [{ type: "reasoning_text", text: "Analyzing..." }]
      }
    ];

    const { calls, outputs } = mapsFor(items);
    const [chunk] = segmentAssistantItems(items, calls, outputs);
    if (chunk.kind !== "activity") throw new Error("expected activity chunk");

    expect(chunk.isActive).toBe(true);
    expect(summarizeActivityChunk(chunk)).toEqual({
      text: "Thinking",
      shimmer: true
    });
  });
});
