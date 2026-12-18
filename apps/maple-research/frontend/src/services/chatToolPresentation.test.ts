import { describe, expect, test } from "bun:test";
import {
  chatReasoningStatus,
  chatToolCallStatus,
  chatToolIconKind,
  chatToolOutputStatus,
  chatToolParts,
  chatToolTitle,
  chatWebSearchStatus,
  estimateThinkingSeconds,
  formatChatToolArguments
} from "./chatToolPresentation";

describe("chatToolTitle", () => {
  test("uses the query for web search", () => {
    expect(chatToolTitle("web_search", '{"query":"maple privacy"}')).toBe(
      'Web Search: "maple privacy"'
    );
  });

  test("summarizes one or several opened URLs", () => {
    expect(chatToolTitle("open_urls", '{"urls":["https://example.com"]}')).toBe(
      "Open URL: https://example.com"
    );
    expect(
      chatToolTitle("open_urls", '{"urls":["https://example.com","https://example.org"]}')
    ).toBe("Open URLs: 2 pages");
  });

  test("gives automatic image descriptions a readable title", () => {
    expect(chatToolTitle("read_image", '{"image_number":2,"content_index":1}')).toBe(
      "Read image: Image 2"
    );
  });

  test("keeps an unknown canonical function name recognizable", () => {
    expect(chatToolTitle("lookup_record", "{}")).toBe("lookup_record");
    expect(chatToolTitle("function", "{}")).toBe("Tool call");
  });
});

describe("chatToolCallStatus", () => {
  test("keeps a completed function-call item active until a result exists", () => {
    expect(chatToolCallStatus("completed", [])).toBe("active");
  });

  test("settles from an associated output even when it renders separately", () => {
    expect(chatToolCallStatus("completed", [{ output: "result", status: "completed" }])).toBe(
      "completed"
    );
    expect(chatToolCallStatus("completed", [{ output: "", status: undefined }])).toBe("completed");
  });

  test("keeps an explicitly active output active even when partial text exists", () => {
    expect(chatToolCallStatus("completed", [{ output: "partial", status: "in_progress" }])).toBe(
      "active"
    );
  });

  test("gives failure and incomplete output states precedence over result text", () => {
    expect(chatToolCallStatus("completed", [{ output: "failed", status: "error" }])).toBe("error");
    expect(chatToolCallStatus("completed", [{ output: "partial", status: "incomplete" }])).toBe(
      "incomplete"
    );
  });
});

describe("standalone Chat tool statuses", () => {
  test("preserves active, incomplete, error, and completed output states", () => {
    expect(chatToolOutputStatus("in_progress")).toBe("active");
    expect(chatToolOutputStatus("incomplete")).toBe("incomplete");
    expect(chatToolOutputStatus("error")).toBe("error");
    expect(chatToolOutputStatus("completed")).toBe("completed");
  });

  test("preserves native web search states", () => {
    expect(chatWebSearchStatus("searching")).toBe("active");
    expect(chatWebSearchStatus("completed")).toBe("completed");
    expect(chatWebSearchStatus("incomplete")).toBe("incomplete");
    expect(chatWebSearchStatus("failed")).toBe("error");
  });

  test("preserves streaming, incomplete, error, and completed reasoning states", () => {
    expect(chatReasoningStatus("streaming")).toBe("active");
    expect(chatReasoningStatus("in_progress")).toBe("active");
    expect(chatReasoningStatus("incomplete")).toBe("incomplete");
    expect(chatReasoningStatus("error")).toBe("error");
    expect(chatReasoningStatus("failed")).toBe("error");
    expect(chatReasoningStatus("completed")).toBe("completed");
    expect(chatReasoningStatus(undefined)).toBe("completed");
  });
});

test("formatChatToolArguments prettifies JSON without changing non-JSON input", () => {
  expect(formatChatToolArguments('{"query":"maple"}')).toBe('{\n  "query": "maple"\n}');
  expect(formatChatToolArguments("raw arguments")).toBe("raw arguments");
});

describe("chatToolParts and icons", () => {
  test("splits web search and open_url into compact action labels and chips", () => {
    expect(chatToolParts("web_search", '{"query":"maple privacy"}')).toEqual({
      actionLabel: "Web search",
      targetChip: "maple privacy",
      targetTooltip: "maple privacy",
      summaryText: 'Web search: "maple privacy"'
    });

    expect(
      chatToolParts("open_url", '{"url":"https://github.com/MaplePrivacyLabs/Maple/"}')
    ).toEqual({
      actionLabel: "Open URL",
      targetChip: "github.com/MaplePrivacyLabs/Maple",
      targetTooltip: "https://github.com/MaplePrivacyLabs/Maple/",
      summaryText: "Open URL: github.com/MaplePrivacyLabs/Maple"
    });

    expect(
      chatToolParts("open_urls", '{"urls":["https://example.com","https://example.org"]}')
    ).toEqual({
      actionLabel: "Open URLs",
      targetChip: "2 pages",
      targetTooltip: "https://example.com\nhttps://example.org",
      summaryText: "Open URLs: 2 pages"
    });
  });

  test("maps search, web, image, and generic tool icons cleanly", () => {
    expect(chatToolIconKind("web_search")).toBe("search");
    expect(chatToolIconKind("open_url")).toBe("web");
    expect(chatToolIconKind("open_urls")).toBe("web");
    expect(chatToolIconKind("read_image")).toBe("image");
    expect(chatToolIconKind("lookup_record")).toBe("generic");
  });

  test("estimates at least 1 second for short thoughts", () => {
    expect(estimateThinkingSeconds("")).toBe(1);
    expect(estimateThinkingSeconds("short thought")).toBe(1);
    expect(estimateThinkingSeconds(Array.from({ length: 52 }, () => "word").join(" "))).toBe(2);
  });
});
