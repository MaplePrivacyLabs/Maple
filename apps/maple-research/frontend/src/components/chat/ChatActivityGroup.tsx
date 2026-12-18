import { useState, type ReactNode } from "react";
import {
  Blocks,
  Brain,
  ChevronRight,
  FilePenLine,
  FileSearch,
  Globe2,
  Image,
  Loader2,
  Search,
  SquareTerminal,
  Wrench
} from "lucide-react";
import type { LucideIcon } from "lucide-react";
import { Markdown, ThinkingBlock, ThinkingShimmer } from "@/components/markdown";
import {
  summarizeActivityChunk,
  type ChatActivityChunk,
  type ChatActivityStep,
  type ChatActivityThinkingStep,
  type ChatActivityToolStep
} from "@/services/chatActivityChunks";
import type { ChatActivityIconKind } from "@/services/chatToolPresentation";
import { toolKindLabel } from "@/services/toolPresentation";
import { truncateMarkdownPreservingLinks } from "@/utils/markdown";
import { cn } from "@/utils/utils";

const ACTIVITY_ICONS: Record<ChatActivityIconKind, LucideIcon> = {
  thinking: Brain,
  search: Search,
  web: Globe2,
  image: Image,
  shell: SquareTerminal,
  "file-read": FileSearch,
  "file-write": FilePenLine,
  mcp: Blocks,
  generic: Wrench
};

const TOOL_STATUS_LABELS = {
  active: "In progress",
  completed: "Completed",
  incomplete: "Incomplete",
  error: "Failed"
} as const;

function ActivityStepDetails({ input, output }: { input?: string; output?: string }) {
  const [isOutputExpanded, setIsOutputExpanded] = useState(false);
  const preview = output ? truncateMarkdownPreservingLinks(output, 150) : "";
  const hasMore = Boolean(output && output.length > 150);

  return (
    <div className="space-y-2 pb-1 pt-1.5">
      {input?.trim() ? (
        <div>
          <p className="mb-1 text-[11px] font-medium uppercase tracking-wide text-muted-foreground">
            Input
          </p>
          <pre className="max-h-56 overflow-auto whitespace-pre-wrap break-words rounded-lg bg-muted/40 px-2.5 py-2 font-mono text-xs text-muted-foreground">
            {input}
          </pre>
        </div>
      ) : null}
      {output !== undefined && output.length > 0 ? (
        <div>
          <p className="mb-1 text-[11px] font-medium uppercase tracking-wide text-muted-foreground">
            Output
          </p>
          <div className="text-sm text-foreground/80">
            <Markdown content={isOutputExpanded ? output : preview} />
            {hasMore ? (
              <button
                type="button"
                onClick={() => setIsOutputExpanded((expanded) => !expanded)}
                aria-expanded={isOutputExpanded}
                className="mt-1 text-xs font-medium text-primary hover:text-primary/80"
              >
                {isOutputExpanded ? "Show less" : "Show more"}
              </button>
            ) : null}
          </div>
        </div>
      ) : null}
    </div>
  );
}

function StepRailRow({
  iconKind,
  status,
  hasAbove,
  hasBelow,
  header,
  details
}: {
  iconKind: ChatActivityIconKind;
  status: ChatActivityStep["status"];
  hasAbove: boolean;
  hasBelow: boolean;
  header: ReactNode;
  details?: ReactNode;
}) {
  const StepIcon = ACTIVITY_ICONS[iconKind];

  return (
    <div className="flex gap-2.5">
      <div className="relative flex w-[22px] shrink-0 justify-center pt-[5px]">
        {hasAbove ? (
          <span
            aria-hidden="true"
            className="absolute left-1/2 top-0 h-[16px] w-px -translate-x-1/2 bg-border"
          />
        ) : null}
        {hasBelow ? (
          <span
            aria-hidden="true"
            className="absolute bottom-0 left-1/2 top-[16px] w-px -translate-x-1/2 bg-border"
          />
        ) : null}
        <span
          aria-hidden="true"
          className={cn(
            "relative z-[1] flex h-[22px] w-[22px] items-center justify-center rounded-full border bg-background",
            status === "error"
              ? "border-[hsl(var(--maple-error-foreground))]/40 text-[hsl(var(--maple-error-foreground))]"
              : status === "incomplete"
                ? "border-[hsl(var(--maple-warning-foreground))]/40 text-[hsl(var(--maple-warning-foreground))]"
                : "border-border text-muted-foreground"
          )}
        >
          <StepIcon className={cn("h-3 w-3", status === "active" && "opacity-50")} />
        </span>
      </div>

      <div className="flex min-w-0 flex-1 flex-col items-start py-1">
        {header}
        {details ? <div className="w-full min-w-0">{details}</div> : null}
      </div>
    </div>
  );
}

function ThinkingStepRow({
  step,
  hasAbove,
  hasBelow,
  isOpen,
  onToggle
}: {
  step: ChatActivityThinkingStep;
  hasAbove: boolean;
  hasBelow: boolean;
  isOpen: boolean;
  onToggle: () => void;
}) {
  const hasText = Boolean(step.content.trim());
  const label = step.isThinking ? "Thinking" : `Thought for ${step.estimatedSeconds}s`;
  const failed = step.status === "error";
  const incomplete = step.status === "incomplete";
  const accessibleLabel = failed ? `${label}, Failed` : incomplete ? `${label}, Incomplete` : label;

  const statusBadge = failed ? (
    <span className="shrink-0 text-xs font-normal text-[hsl(var(--maple-error-foreground))]">
      Failed
    </span>
  ) : incomplete ? (
    <span className="shrink-0 text-xs font-normal text-[hsl(var(--maple-warning-foreground))]">
      Incomplete
    </span>
  ) : null;

  if (!hasText) {
    return (
      <StepRailRow
        iconKind="thinking"
        status={step.status}
        hasAbove={hasAbove}
        hasBelow={hasBelow}
        header={
          <div
            aria-label={accessibleLabel}
            className="-ml-1.5 flex min-h-[24px] max-w-full items-center gap-1.5 rounded-md px-1.5 text-sm font-medium text-muted-foreground"
          >
            {step.isThinking ? <ThinkingShimmer /> : <span>{label}</span>}
            {statusBadge}
          </div>
        }
      />
    );
  }

  return (
    <StepRailRow
      iconKind="thinking"
      status={step.status}
      hasAbove={hasAbove}
      hasBelow={hasBelow}
      header={
        <button
          type="button"
          onClick={onToggle}
          aria-expanded={isOpen}
          aria-label={accessibleLabel}
          className="-ml-1.5 flex min-h-[24px] max-w-full items-center gap-1.5 rounded-md px-1.5 text-left text-sm font-medium text-foreground transition-colors hover:bg-muted/50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
        >
          <span className={cn("truncate", step.isThinking && "text-muted-foreground")}>
            {step.isThinking ? <ThinkingShimmer /> : label}
          </span>
          {statusBadge}
          <ChevronRight
            aria-hidden="true"
            className={cn(
              "h-3.5 w-3.5 shrink-0 text-muted-foreground transition-transform duration-150",
              isOpen && "rotate-90"
            )}
          />
        </button>
      }
      details={
        isOpen ? (
          <div className="pb-1 pt-1.5 whitespace-pre-wrap text-sm leading-relaxed text-muted-foreground">
            {step.content}
          </div>
        ) : undefined
      }
    />
  );
}

function ToolStepRow({
  step,
  hasAbove,
  hasBelow
}: {
  step: ChatActivityToolStep;
  hasAbove: boolean;
  hasBelow: boolean;
}) {
  const [isOpen, setIsOpen] = useState(step.status === "error");
  const hasDetails = Boolean(step.input?.trim() || (step.output && step.output.length > 0));
  const statusLabel = TOOL_STATUS_LABELS[step.status];
  const accessibleLabel = `${toolKindLabel(step.toolKind)}: ${step.title}, ${statusLabel}`;

  const headerContent = (
    <>
      <span
        className={cn(
          "shrink-0 font-medium",
          step.status === "active" ? "text-muted-foreground" : "text-foreground"
        )}
      >
        {step.actionLabel}
      </span>
      {step.targetChip ? (
        <span
          title={step.targetTooltip ?? step.targetChip}
          className="min-w-0 max-w-[min(100%,26rem)] truncate rounded-md bg-muted/60 px-1.5 py-0.5 font-mono text-xs font-normal text-muted-foreground"
        >
          {step.targetChip}
        </span>
      ) : null}
      {step.status === "active" ? (
        <Loader2
          aria-hidden="true"
          className="h-3.5 w-3.5 shrink-0 animate-spin text-muted-foreground"
        />
      ) : step.status === "error" ? (
        <span className="shrink-0 text-xs font-normal text-[hsl(var(--maple-error-foreground))]">
          Failed
        </span>
      ) : step.status === "incomplete" ? (
        <span className="shrink-0 text-xs font-normal text-[hsl(var(--maple-warning-foreground))]">
          Incomplete
        </span>
      ) : null}
      {hasDetails ? (
        <ChevronRight
          aria-hidden="true"
          className={cn(
            "h-3.5 w-3.5 shrink-0 text-muted-foreground transition-transform duration-150",
            isOpen && "rotate-90"
          )}
        />
      ) : null}
    </>
  );

  return (
    <StepRailRow
      iconKind={step.icon}
      status={step.status}
      hasAbove={hasAbove}
      hasBelow={hasBelow}
      header={
        hasDetails ? (
          <button
            type="button"
            onClick={() => setIsOpen((open) => !open)}
            aria-expanded={isOpen}
            aria-label={accessibleLabel}
            className="-ml-1.5 flex min-h-[24px] max-w-full items-center gap-2 rounded-md px-1.5 text-left text-sm transition-colors hover:bg-muted/50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          >
            {headerContent}
          </button>
        ) : (
          <div
            role="status"
            aria-label={accessibleLabel}
            className="-ml-1.5 flex min-h-[24px] max-w-full items-center gap-2 rounded-md px-1.5 text-sm"
          >
            {headerContent}
          </div>
        )
      }
      details={
        hasDetails && isOpen ? (
          <ActivityStepDetails input={step.input} output={step.output} />
        ) : undefined
      }
    />
  );
}

function liveStatusAnnouncement(
  chunk: ChatActivityChunk,
  stepCountLabel: string,
  summaryText: string,
  isStandaloneThinking: boolean
): string {
  if (isStandaloneThinking) {
    const thought = chunk.steps[0] as ChatActivityThinkingStep;
    if (thought.isThinking) return "Thinking";
    const unit = thought.estimatedSeconds === 1 ? "second" : "seconds";
    const base = `Thought for ${thought.estimatedSeconds} ${unit}`;
    if (thought.status === "error") return `${base}, Failed`;
    if (thought.status === "incomplete") return `${base}, Incomplete`;
    return base;
  }

  if (chunk.isActive) {
    let activeStep: ChatActivityStep | undefined;
    for (let i = chunk.steps.length - 1; i >= 0; i--) {
      if (chunk.steps[i].status === "active") {
        activeStep = chunk.steps[i];
        break;
      }
    }
    if (activeStep?.kind === "tool") {
      return `${toolKindLabel(activeStep.toolKind)}: ${activeStep.title}, In progress`;
    }
    if (activeStep?.kind === "thinking") {
      return "Thinking";
    }
  }

  const parts = [stepCountLabel];
  if (summaryText) parts.push(summaryText);
  if (chunk.isActive) parts.push("In progress");
  else if (chunk.hasError) parts.push("Failed");
  else if (chunk.hasIncomplete) parts.push("Incomplete");
  else parts.push("Completed");
  return parts.join(", ");
}

export function ChatActivityGroup({
  chunk,
  defaultExpanded = false
}: {
  chunk: ChatActivityChunk;
  defaultExpanded?: boolean;
}) {
  const isStandaloneThinking = chunk.steps.length === 1 && chunk.steps[0].kind === "thinking";
  const [isExpanded, setIsExpanded] = useState(defaultExpanded);
  const [expandedThinkingIds, setExpandedThinkingIds] = useState<ReadonlySet<string>>(() =>
    defaultExpanded && isStandaloneThinking ? new Set([chunk.steps[0].id]) : new Set()
  );

  const toggleThinkingStep = (stepId: string) => {
    setExpandedThinkingIds((prev) => {
      const next = new Set(prev);
      if (next.has(stepId)) next.delete(stepId);
      else next.add(stepId);
      return next;
    });
  };

  const handleStandaloneThinkingExpandedChange = (stepId: string, nextOpen: boolean) => {
    setExpandedThinkingIds((prev) => {
      const next = new Set(prev);
      if (nextOpen) next.add(stepId);
      else next.delete(stepId);
      return next;
    });
    // Preserve reading state if a tool call subsequently promotes this chunk into a grouped rail.
    setIsExpanded(nextOpen);
  };

  const stepCountLabel = `${chunk.steps.length} ${chunk.steps.length === 1 ? "step" : "steps"}`;
  const summary = summarizeActivityChunk(chunk);
  const liveAnnouncement = liveStatusAnnouncement(
    chunk,
    stepCountLabel,
    summary.text,
    isStandaloneThinking
  );

  if (isStandaloneThinking) {
    const thought = chunk.steps[0] as ChatActivityThinkingStep;
    return (
      <div data-history-anchor-ids={chunk.anchorIds.join(" ")} className="mb-1">
        <span className="sr-only" role="status" aria-live="polite" aria-atomic="true">
          {liveAnnouncement}
        </span>
        <ThinkingBlock
          content={thought.content}
          isThinking={thought.isThinking}
          status={thought.status}
          expanded={expandedThinkingIds.has(thought.id)}
          onExpandedChange={(nextOpen) =>
            handleStandaloneThinkingExpandedChange(thought.id, nextOpen)
          }
        />
      </div>
    );
  }

  const ariaLabelParts = [stepCountLabel];
  if (summary.text) ariaLabelParts.push(summary.text);
  if (chunk.isActive) ariaLabelParts.push("In progress");
  else if (chunk.hasError) ariaLabelParts.push("Failed");
  else if (chunk.hasIncomplete) ariaLabelParts.push("Incomplete");

  return (
    <div data-history-anchor-ids={chunk.anchorIds.join(" ")} className="my-1">
      <span className="sr-only" role="status" aria-live="polite" aria-atomic="true">
        {liveAnnouncement}
      </span>

      <button
        type="button"
        onClick={() => setIsExpanded((open) => !open)}
        aria-expanded={isExpanded}
        aria-label={ariaLabelParts.join(", ")}
        className="group/chunk flex min-h-8 max-w-full items-center gap-2.5 rounded-lg py-1 pl-0.5 pr-2 text-left text-sm text-muted-foreground transition-colors hover:bg-muted/50 hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        <span className="flex w-[22px] shrink-0 items-center justify-center">
          <ChevronRight
            aria-hidden="true"
            className={cn(
              "h-3.5 w-3.5 text-muted-foreground transition-transform duration-150",
              isExpanded && "rotate-90"
            )}
          />
        </span>

        <span className="shrink-0 font-medium">{stepCountLabel}</span>

        <span
          aria-hidden="true"
          className="flex shrink-0 items-center gap-1.5 text-muted-foreground/80"
        >
          {chunk.icons.map((iconKind) => {
            const Icon = ACTIVITY_ICONS[iconKind];
            return <Icon key={iconKind} className="h-3.5 w-3.5" />;
          })}
        </span>

        {!isExpanded && summary.text ? (
          <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground/80">
            {summary.shimmer ? <ThinkingShimmer label={summary.text} /> : summary.text}
          </span>
        ) : null}

        {chunk.isActive && !summary.shimmer ? (
          <Loader2
            aria-hidden="true"
            className="h-3.5 w-3.5 shrink-0 animate-spin text-muted-foreground"
          />
        ) : !chunk.isActive && chunk.hasError ? (
          <span className="shrink-0 text-xs text-[hsl(var(--maple-error-foreground))]">Failed</span>
        ) : !chunk.isActive && chunk.hasIncomplete ? (
          <span className="shrink-0 text-xs text-[hsl(var(--maple-warning-foreground))]">
            Incomplete
          </span>
        ) : null}
      </button>

      {isExpanded ? (
        <div className="mb-1.5 mt-0.5 pl-0.5">
          {chunk.steps.map((step, index) => {
            const hasAbove = index > 0;
            const hasBelow = index < chunk.steps.length - 1;
            if (step.kind === "thinking") {
              return (
                <ThinkingStepRow
                  key={step.id}
                  step={step}
                  hasAbove={hasAbove}
                  hasBelow={hasBelow}
                  isOpen={expandedThinkingIds.has(step.id)}
                  onToggle={() => toggleThinkingStep(step.id)}
                />
              );
            }
            return (
              <ToolStepRow key={step.id} step={step} hasAbove={hasAbove} hasBelow={hasBelow} />
            );
          })}
        </div>
      ) : null}
    </div>
  );
}
