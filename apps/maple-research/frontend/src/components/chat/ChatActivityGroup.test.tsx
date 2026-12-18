import { describe, expect, test } from "bun:test";
import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { renderToStaticMarkup } from "react-dom/server";
import type { ChatActivityChunk } from "@/services/chatActivityChunks";
import { ChatActivityGroup } from "./ChatActivityGroup";

const sampleChunk: ChatActivityChunk = {
  kind: "activity",
  id: "activity-r1",
  anchorIds: ["r1", "tc1", "to1", "r2", "tc2", "to2"],
  icons: ["thinking", "web", "search"],
  isActive: false,
  hasError: false,
  hasIncomplete: false,
  steps: [
    {
      kind: "thinking",
      id: "r1",
      anchorIds: ["r1"],
      icon: "thinking",
      content: "Check the GitHub repository first.",
      isThinking: false,
      estimatedSeconds: 1,
      status: "completed"
    },
    {
      kind: "tool",
      id: "tc1",
      anchorIds: ["tc1", "to1"],
      icon: "web",
      toolKind: "web",
      toolName: "open_url",
      pageCount: 1,
      actionLabel: "Open URL",
      targetChip: "github.com/MaplePrivacyLabs/Maple",
      targetTooltip: "https://github.com/MaplePrivacyLabs/Maple",
      summaryText: "Open URL: github.com/MaplePrivacyLabs/Maple",
      title: "Open URL: https://github.com/MaplePrivacyLabs/Maple",
      status: "completed",
      input: '{\n  "url": "https://github.com/MaplePrivacyLabs/Maple"\n}',
      output: "Maple repository README"
    },
    {
      kind: "thinking",
      id: "r2",
      anchorIds: ["r2"],
      icon: "thinking",
      content: Array.from({ length: 156 }, () => "word").join(" "),
      isThinking: false,
      estimatedSeconds: 6,
      status: "completed"
    },
    {
      kind: "tool",
      id: "tc2",
      anchorIds: ["tc2", "to2"],
      icon: "search",
      toolKind: "web",
      toolName: "web_search",
      actionLabel: "Web search",
      targetChip: 'site:github.com/MaplePrivacyLabs/Maple "ThinkingBlock"',
      targetTooltip: 'site:github.com/MaplePrivacyLabs/Maple "ThinkingBlock"',
      summaryText: 'Web search: "site:github.com/MaplePrivacyLabs/Maple \\"ThinkingBlock\\""',
      title: 'Web Search: "site:github.com/MaplePrivacyLabs/Maple \\"ThinkingBlock\\""',
      status: "completed",
      input: '{\n  "query": "site:github.com/MaplePrivacyLabs/Maple \\"ThinkingBlock\\""\n}',
      output: "Found ThinkingBlock in markdown.tsx"
    }
  ]
};

describe("ChatActivityGroup", () => {
  test("renders collapsed by default with step count, summary, live status region, and all history anchor IDs", () => {
    const markup = renderToStaticMarkup(<ChatActivityGroup chunk={sampleChunk} />);

    expect(markup).toContain('data-history-anchor-ids="r1 tc1 to1 r2 tc2 to2"');
    expect(markup).toContain('aria-expanded="false"');
    expect(markup).toContain('role="status"');
    expect(markup).toContain('aria-live="polite"');
    expect(markup).toContain('aria-atomic="true"');
    expect(markup).toContain("4 steps, 1 search · 1 page, Completed");
    expect(markup).toContain("4 steps");
    expect(markup).toContain("1 search · 1 page");
    expect(markup).not.toContain("Thought for 1s");
    expect(markup).not.toContain(">Completed<");
  });

  test("renders the expanded timeline rail with thinking steps and tool chips without Completed noise", () => {
    const markup = renderToStaticMarkup(<ChatActivityGroup chunk={sampleChunk} defaultExpanded />);

    expect(markup).toContain('aria-expanded="true"');
    expect(markup).toContain("4 steps");
    expect(markup).toContain("Thought for 1s");
    expect(markup).toContain("Thought for 6s");
    expect(markup).toContain("Open URL");
    expect(markup).toContain("github.com/MaplePrivacyLabs/Maple");
    expect(markup).toContain("Web search");
    expect(markup).not.toContain(">Completed<");
  });

  test("renders failed status on collapsed header and opens failed step details when expanded", () => {
    const failedChunk: ChatActivityChunk = {
      ...sampleChunk,
      hasError: true,
      steps: [
        sampleChunk.steps[0],
        {
          ...(sampleChunk.steps[1] as Extract<
            ChatActivityChunk["steps"][number],
            { kind: "tool" }
          >),
          status: "error",
          output: "Network timeout"
        }
      ]
    };

    const collapsed = renderToStaticMarkup(<ChatActivityGroup chunk={failedChunk} />);
    expect(collapsed).toContain("Failed");

    const expanded = renderToStaticMarkup(
      <ChatActivityGroup chunk={failedChunk} defaultExpanded />
    );
    expect(expanded).toContain("Failed");
    expect(expanded).toContain("Network timeout");
  });

  test("renders live thinking shimmer when the active step is reasoning", () => {
    const activeChunk: ChatActivityChunk = {
      kind: "activity",
      id: "activity-live",
      anchorIds: ["tc1", "r2"],
      icons: ["search", "thinking"],
      isActive: true,
      hasError: false,
      hasIncomplete: false,
      steps: [
        sampleChunk.steps[3],
        {
          kind: "thinking",
          id: "r2",
          anchorIds: ["r2"],
          icon: "thinking",
          content: "Synthesizing results...",
          isThinking: true,
          estimatedSeconds: 1,
          status: "active"
        }
      ]
    };

    const markup = renderToStaticMarkup(<ChatActivityGroup chunk={activeChunk} />);
    expect(markup).toContain("2 steps");
    expect(markup).toContain("thinking-shimmer");
    expect(markup).toContain("Thinking");
  });

  test("toggles the chunk and individual steps interactively and stays open as steps stream in", () => {
    let renderer!: ReactTestRenderer;
    act(() => {
      renderer = create(<ChatActivityGroup chunk={sampleChunk} />);
    });

    const toggleChunk = () => renderer.root.findAllByType("button")[0];
    expect(toggleChunk().props["aria-expanded"]).toBe(false);

    // Expand the activity chunk to show the vertical timeline rail
    act(() => {
      toggleChunk().props.onClick();
    });
    expect(toggleChunk().props["aria-expanded"]).toBe(true);
    const expandedButtons = renderer.root.findAllByType("button");
    // 1 chunk toggle + 4 step toggles
    expect(expandedButtons).toHaveLength(5);

    // Expand the first thinking step and the first tool step
    act(() => {
      expandedButtons[1].props.onClick();
      expandedButtons[2].props.onClick();
    });
    expect(renderer.root.findAllByType("button")[1].props["aria-expanded"]).toBe(true);
    expect(renderer.root.findAllByType("button")[2].props["aria-expanded"]).toBe(true);

    // Streaming a new step into the same chunk keeps it open
    const nextChunk: ChatActivityChunk = {
      ...sampleChunk,
      anchorIds: [...sampleChunk.anchorIds, "r3"],
      steps: [
        ...sampleChunk.steps,
        {
          kind: "thinking",
          id: "r3",
          anchorIds: ["r3"],
          icon: "thinking",
          content: "Synthesizing final answer.",
          isThinking: false,
          estimatedSeconds: 1,
          status: "completed"
        }
      ]
    };
    act(() => {
      renderer.update(<ChatActivityGroup chunk={nextChunk} />);
    });
    expect(toggleChunk().props["aria-expanded"]).toBe(true);
    expect(renderer.root.findAllByType("button")).toHaveLength(6);

    act(() => {
      renderer.unmount();
    });
  });

  test("preserves expanded thinking when a tool call streams into a single-thought chunk", () => {
    const standaloneThinkingChunk: ChatActivityChunk = {
      kind: "activity",
      id: "activity-r1",
      anchorIds: ["r1"],
      icons: ["thinking"],
      isActive: true,
      hasError: false,
      hasIncomplete: false,
      steps: [
        {
          kind: "thinking",
          id: "r1",
          anchorIds: ["r1"],
          icon: "thinking",
          content: "Inspecting the Maple repository structure...",
          isThinking: true,
          estimatedSeconds: 1,
          status: "active"
        }
      ]
    };

    let renderer!: ReactTestRenderer;
    act(() => {
      renderer = create(<ChatActivityGroup chunk={standaloneThinkingChunk} />);
    });

    // User expands the initial streaming ThinkingBlock while reading
    const initialButton = renderer.root.findAllByType("button")[0];
    expect(initialButton.props["aria-expanded"]).toBe(false);
    act(() => {
      initialButton.props.onClick();
    });
    expect(renderer.root.findAllByType("button")[0].props["aria-expanded"]).toBe(true);

    // First tool call arrives in the same chunk (stable key activity-r1)
    const promotedChunk: ChatActivityChunk = {
      kind: "activity",
      id: "activity-r1",
      anchorIds: ["r1", "tc1"],
      icons: ["thinking", "search"],
      isActive: true,
      hasError: false,
      hasIncomplete: false,
      steps: [
        {
          kind: "thinking",
          id: "r1",
          anchorIds: ["r1"],
          icon: "thinking",
          content: "Inspecting the Maple repository structure...",
          isThinking: false,
          estimatedSeconds: 1,
          status: "completed"
        },
        {
          kind: "tool",
          id: "tc1",
          anchorIds: ["tc1"],
          icon: "search",
          toolKind: "web",
          toolName: "web_search",
          actionLabel: "Web search",
          targetChip: "MaplePrivacyLabs/Maple",
          summaryText: 'Web search: "MaplePrivacyLabs/Maple"',
          title: 'Web Search: "MaplePrivacyLabs/Maple"',
          status: "active",
          input: '{\n  "query": "MaplePrivacyLabs/Maple"\n}'
        }
      ]
    };

    act(() => {
      renderer.update(<ChatActivityGroup chunk={promotedChunk} />);
    });

    const buttons = renderer.root.findAllByType("button");
    // Group header + thinking step both remain open so the reasoning text stays visible
    expect(buttons[0].props["aria-expanded"]).toBe(true);
    expect(buttons[1].props["aria-expanded"]).toBe(true);
    expect(JSON.stringify(renderer.toJSON())).toContain(
      "Inspecting the Maple repository structure..."
    );

    // Live region announces the active tool call
    const statusRegion = renderer.root.find((node) => node.props.role === "status");
    expect(statusRegion.props["aria-live"]).toBe("polite");
    expect(statusRegion.props["aria-atomic"]).toBe("true");
    expect(statusRegion.children.join("")).toBe(
      'Web tool: Web Search: "MaplePrivacyLabs/Maple", In progress'
    );

    act(() => {
      renderer.unmount();
    });
  });

  test("surfaces incomplete and failed reasoning states on collapsed and expanded activity groups", () => {
    const incompleteReasoningChunk: ChatActivityChunk = {
      kind: "activity",
      id: "activity-canceled",
      anchorIds: ["tc1", "r2"],
      icons: ["search", "thinking"],
      isActive: false,
      hasError: false,
      hasIncomplete: true,
      steps: [
        sampleChunk.steps[3],
        {
          kind: "thinking",
          id: "r2",
          anchorIds: ["r2"],
          icon: "thinking",
          content: "Partial thought before cancel.",
          isThinking: false,
          estimatedSeconds: 1,
          status: "incomplete"
        }
      ]
    };

    const collapsed = renderToStaticMarkup(<ChatActivityGroup chunk={incompleteReasoningChunk} />);
    expect(collapsed).toContain("Incomplete");
    expect(collapsed).toContain(
      "2 steps, Web search: &quot;site:github.com/MaplePrivacyLabs/Maple \\&quot;ThinkingBlock\\&quot;&quot;, Incomplete"
    );

    const expanded = renderToStaticMarkup(
      <ChatActivityGroup chunk={incompleteReasoningChunk} defaultExpanded />
    );
    expect(expanded).toContain('aria-label="Thought for 1s, Incomplete"');
  });
});
