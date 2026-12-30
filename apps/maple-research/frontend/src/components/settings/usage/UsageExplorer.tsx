import { useMemo } from "react";
import { formatUsdFromCredits } from "@/billing/apiKeyBillingApi";
import type { UsageApiKeySummary, UsageRange, UsageResponse } from "@/billing/usageApi";
import { resolveApiKeyLabel, type ApiKeyLabelInfo } from "@/components/settings/api/useApiKeys";
import { SettingsSection } from "@/components/settings/SettingsPage";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectSeparator,
  SelectTrigger,
  SelectValue
} from "@/components/ui/select";
import { cn } from "@/utils/utils";
import { Legend, ShareBar, SplitBar, StackedBars, Swatch, type StackDatum } from "./charts";
import {
  modelColor,
  ORIGIN_COLOR,
  ORIGIN_LABEL,
  ORIGINS,
  TOKEN_COLOR,
  TOKEN_KINDS,
  TOKEN_LABEL,
  type ModelColors,
  type UsageOrigin
} from "./palette";
import { ErrorBlock, LoadingBlock, SectionHeader, Segmented, StatTile } from "./ui";
import {
  extraCreditSpan,
  fmt,
  fmtCompact,
  fmtCredits,
  fmtDay,
  fmtPct,
  fmtWeekday,
  originMix,
  rangeLabel,
  rangeOptions,
  sortModels,
  summarizeDays,
  tokenTotal,
  type DailyChart as DailyChartData,
  type DayBucket,
  type OriginCredits,
  type Metric,
  type RangeSummary,
  type Split,
  type TokenTotals,
  type UsagePlanKind
} from "./usageData";

type UsageState = {
  data: UsageResponse | undefined;
  isError: boolean;
  isPlaceholderData: boolean;
  refetch: () => void;
};

function RangeSelect({
  value,
  onChange,
  today
}: {
  value: UsageRange;
  onChange: (value: UsageRange) => void;
  today: string;
}) {
  const { current, past } = rangeOptions(today);
  return (
    <Select value={value} onValueChange={(v) => onChange(v as UsageRange)}>
      <SelectTrigger className="h-9 w-[13.5rem] bg-card text-sm" aria-label="Usage range">
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        <SelectItem value="last_30_days">Last 30 days</SelectItem>
        <SelectItem value={current.value}>{current.label}</SelectItem>
        <SelectSeparator />
        <SelectGroup>
          <SelectLabel className="text-xs text-muted-foreground">Previous months</SelectLabel>
          {past.map((m) => (
            <SelectItem key={m.value} value={m.value}>
              {m.label}
            </SelectItem>
          ))}
        </SelectGroup>
      </SelectContent>
    </Select>
  );
}

function TokenBreakdown({
  tokens,
  cachedReported
}: {
  tokens: TokenTotals;
  cachedReported: number;
}) {
  const total = tokenTotal(tokens);
  return (
    <div>
      <div className="mt-3">
        <SplitBar
          parts={TOKEN_KINDS.map((k) => ({
            key: k,
            label: TOKEN_LABEL[k],
            value: tokens[k],
            color: TOKEN_COLOR[k]
          }))}
        />
      </div>
      <div className="mt-3 grid grid-cols-3 gap-3">
        {TOKEN_KINDS.map((k) => {
          // No model reported a cached count in this range: unknown, not zero.
          const unreported = k === "cached" && cachedReported === 0;
          return (
            <div key={k}>
              <p className="inline-flex items-center gap-1.5 text-xs text-muted-foreground">
                <Swatch color={TOKEN_COLOR[k]} /> {TOKEN_LABEL[k]}
              </p>
              <p className="text-base font-semibold tabular-nums">
                {unreported ? "—" : fmtCompact(tokens[k])}
              </p>
              <p className="text-[11px] text-muted-foreground">
                {unreported ? "Not reported" : `${fmtPct(tokens[k], total)} of tokens`}
              </p>
            </div>
          );
        })}
      </div>
      {cachedReported > 0 && (
        <p className="mt-3 text-xs text-muted-foreground">
          {fmtPct(tokens.cached, tokens.input + tokens.cached)} of prompt tokens came from the
          cache.
        </p>
      )}
    </div>
  );
}

function StatTiles({
  summary,
  kind,
  label
}: {
  summary: RangeSummary;
  kind: UsagePlanKind;
  label: string;
}) {
  const tokens = fmtCompact(tokenTotal(summary.tokens));
  if (kind === "free") {
    return (
      <div className="grid gap-3 sm:grid-cols-3">
        <StatTile label="Messages" value={fmt(summary.requests)} sub={label} />
        <StatTile label="Tokens" value={tokens} className="sm:col-span-2">
          <TokenBreakdown tokens={summary.tokens} cachedReported={summary.cachedReported} />
        </StatTile>
      </div>
    );
  }
  const team = kind === "team";
  const origins = usedOrigins(summary.origins);
  return (
    <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
      <StatTile label="Credits used" value={fmtCredits(summary.credits)} sub={label} />
      <StatTile
        label="Requests"
        value={fmt(summary.requests)}
        sub={
          summary.requests > 0
            ? (() => {
                const avg = fmtCredits(summary.credits / summary.requests);
                return `About ${avg} ${avg === "1" ? "credit" : "credits"} each, background requests included`;
              })()
            : "Background requests included"
        }
      />
      <StatTile
        label="Apps"
        sub={
          summary.api > 0
            ? `${fmtPct(summary.api, summary.credits)} through API keys, in any app`
            : undefined
        }
      >
        <div className="mt-3">
          <SplitBar
            parts={origins.map((origin) => ({
              key: origin,
              label: ORIGIN_LABEL[origin],
              value: summary.origins[origin],
              color: ORIGIN_COLOR[origin]
            }))}
          />
        </div>
        <div className="mt-2.5 space-y-1 text-xs">
          {origins.map((origin) => (
            <div key={origin} className="flex items-center justify-between gap-2">
              <span className="inline-flex items-center gap-1.5 text-foreground/80">
                <Swatch color={ORIGIN_COLOR[origin]} /> {ORIGIN_LABEL[origin]}
              </span>
              <span className="tabular-nums text-muted-foreground">
                {fmtCredits(summary.origins[origin])}
              </span>
            </div>
          ))}
        </div>
      </StatTile>
      <StatTile
        label="Tokens"
        value={tokens}
        className={team ? "sm:col-span-2 lg:col-span-3" : "lg:col-span-2"}
      >
        <TokenBreakdown tokens={summary.tokens} cachedReported={summary.cachedReported} />
      </StatTile>
      {!team && (
        <StatTile
          label="Paid from Extra credits"
          value={fmtCredits(summary.extra)}
          sub={
            summary.extra > 0
              ? "Plan credits ran out for part of this range"
              : "Plan credits covered everything"
          }
        />
      )}
    </div>
  );
}

function usedOrigins(credits: OriginCredits): UsageOrigin[] {
  return ORIGINS.filter((origin) => credits[origin] > 0);
}

function dayFooter(day: DayBucket, metric: Metric, free: boolean) {
  return (
    <span className="block space-y-0.5">
      {day.folded.length > 0 && (
        <span className="block">
          More models:{" "}
          {day.folded
            .map(
              (f) =>
                `${f.label} ${metric === "credits" && f.value < 1 ? fmtCredits(f.value) : fmtCompact(f.value)}`
            )
            .join(" · ")}
        </span>
      )}
      <span className="block">
        {fmt(day.requests)} {free ? "messages" : "requests"}
        {day.extraCredits > 0 && metric === "credits" && (
          <>
            {" · "}
            <span className="text-foreground">
              {fmtCredits(day.extraCredits)} from Extra credits
            </span>
          </>
        )}
      </span>
    </span>
  );
}

const SPLIT_WORD: Record<Split, string> = {
  model: "model",
  origin: "app",
  pool: "which balance paid",
  token: "input, cached input and output"
};

function DailyChart({
  chart,
  kind,
  periodStartDate,
  metric,
  setMetric,
  split,
  setSplit
}: {
  chart: DailyChartData;
  kind: UsagePlanKind;
  periodStartDate: string | null;
  metric: Metric;
  setMetric: (metric: Metric) => void;
  split: Split;
  setSplit: (split: Split) => void;
}) {
  const free = kind === "free";
  const data: StackDatum[] = chart.days.map((day) => ({
    key: day.date,
    tick: fmtDay(day.date),
    title: fmtWeekday(day.date),
    values: day.values,
    footer: dayFooter(day, metric, free)
  }));
  const markers =
    !free && periodStartDate && chart.days.some((day) => day.date === periodStartDate)
      ? [{ key: periodStartDate, label: "Plan credits reset" }]
      : [];
  const extraSpan = kind === "credits" && metric === "credits" ? extraCreditSpan(chart.days) : null;
  const ranges = extraSpan
    ? [
        {
          fromKey: extraSpan.from,
          toKey: extraSpan.to,
          label: "Plan credits ran out · Extra credits used"
        }
      ]
    : [];

  const changeMetric = (next: Metric) => {
    setMetric(next);
    if (next === "tokens") setSplit("token");
    else if (split === "token" || (split === "pool" && next !== "credits")) setSplit("model");
  };

  const metricOptions: Metric[] = free ? ["requests", "tokens"] : ["credits", "requests", "tokens"];
  const metricLabel = (m: Metric) =>
    m === "credits" ? "Credits" : m === "requests" ? (free ? "Messages" : "Requests") : "Tokens";
  const splitOptions: Array<{ value: Split; label: string }> = [
    { value: "model", label: "Model" },
    ...(free ? [] : [{ value: "origin" as const, label: "App" }]),
    ...(kind === "credits" && metric === "credits"
      ? [{ value: "pool" as const, label: "Plan / Extra" }]
      : []),
    ...(metric === "tokens" ? [{ value: "token" as const, label: "Token type" }] : [])
  ];
  const unit = metricLabel(metric).toLowerCase();

  return (
    <SettingsSection>
      <SectionHeader
        title={`Daily ${unit}`}
        description={`Each bar is one day, split by ${SPLIT_WORD[split]}.`}
        right={
          <div className="flex flex-col items-start gap-2 sm:items-end">
            <div className="flex items-center gap-2 text-xs text-muted-foreground">
              Show
              <Segmented
                label="Show"
                value={metric}
                onChange={changeMetric}
                options={metricOptions.map((m) => ({ value: m, label: metricLabel(m) }))}
              />
            </div>
            {splitOptions.length > 1 && (
              <div className="flex items-center gap-2 text-xs text-muted-foreground">
                Split by
                <Segmented
                  label="Split by"
                  value={split}
                  onChange={setSplit}
                  options={splitOptions}
                />
              </div>
            )}
          </div>
        }
      />
      <StackedBars
        data={data}
        series={chart.series}
        height={250}
        format={fmtCompact}
        formatValue={metric === "credits" ? fmtCredits : fmt}
        unit={unit}
        ariaLabel={`Daily ${unit}, split by ${SPLIT_WORD[split]}`}
        markers={markers}
        ranges={ranges}
      />
      {chart.series.length > 0 ? (
        <div className="mt-4">
          <Legend items={chart.series} />
        </div>
      ) : (
        <p className="mt-4 text-xs text-muted-foreground">No usage in this range.</p>
      )}
    </SettingsSection>
  );
}

function ModelTable({
  summary,
  free,
  modelColors
}: {
  summary: RangeSummary;
  free: boolean;
  modelColors: ModelColors;
}) {
  const rows = sortModels(summary.byModel, free ? "requests" : "credits");
  const shareOf = (r: (typeof rows)[number]) => (free ? r.requests : r.credits);
  const max = Math.max(...rows.map(shareOf), 1);
  const whole = free ? summary.requests : summary.credits;
  return (
    <SettingsSection>
      <SectionHeader
        title="By model"
        description="Every model that ran for your account in this range, including background requests Maple makes for you."
      />
      {rows.length === 0 ? (
        <p className="text-sm text-muted-foreground">No usage in this range.</p>
      ) : (
        <div className="-mx-4 overflow-x-auto sm:-mx-6">
          <table className="w-full min-w-[46rem] text-sm">
            <thead>
              <tr className="border-b text-left text-xs text-muted-foreground">
                <th className="px-4 pb-2 font-medium sm:pl-6">Model</th>
                <th className="whitespace-nowrap px-3 pb-2 text-right font-medium">
                  {free ? "Messages" : "Requests"}
                </th>
                {TOKEN_KINDS.map((k) => (
                  <th key={k} className="whitespace-nowrap px-3 pb-2 text-right font-medium">
                    <span className="inline-flex items-center gap-1.5">
                      <Swatch color={TOKEN_COLOR[k]} className="h-2 w-2" />
                      {TOKEN_LABEL[k]}
                    </span>
                  </th>
                ))}
                {!free && (
                  <th className="whitespace-nowrap px-3 pb-2 text-right font-medium">Credits</th>
                )}
                <th className="w-[16%] px-4 pb-2 font-medium sm:pr-6">Share</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((row) => {
                const color = modelColor(row.model, modelColors);
                return (
                  <tr key={row.model} className="border-b border-border/50 last:border-0">
                    <td className="px-4 py-2.5 sm:pl-6">
                      <div className="flex items-center gap-2">
                        <Swatch color={color} />
                        <span className="whitespace-nowrap font-medium">{row.label}</span>
                      </div>
                      {!free && (
                        <p className="ml-[18px] mt-0.5 whitespace-nowrap text-[11px] text-muted-foreground">
                          {originMix(row.origins, row.credits)}
                        </p>
                      )}
                    </td>
                    <td className="px-3 py-2.5 text-right tabular-nums text-muted-foreground">
                      {fmt(row.requests)}
                    </td>
                    {TOKEN_KINDS.map((k) => {
                      const unreported = k === "cached" && row.cachedReported === 0;
                      return (
                        <td
                          key={k}
                          className="whitespace-nowrap px-3 py-2.5 text-right tabular-nums text-muted-foreground"
                          title={unreported ? "This model doesn't report cached tokens" : undefined}
                        >
                          {unreported ? "—" : fmtCompact(row.tokens[k])}
                        </td>
                      );
                    })}
                    {!free && (
                      <td className="px-3 py-2.5 text-right font-medium tabular-nums">
                        {fmtCredits(row.credits)}
                      </td>
                    )}
                    <td className="px-4 py-2.5 sm:pr-6">
                      <div className="flex items-center gap-2">
                        <div className="flex-1">
                          <ShareBar value={shareOf(row)} max={max} color={color} />
                        </div>
                        <span className="w-9 text-right text-xs tabular-nums text-muted-foreground">
                          {fmtPct(shareOf(row), whole)}
                        </span>
                      </div>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </SettingsSection>
  );
}

function ApiKeyFilterSelect({
  value,
  onChange,
  apiKeys,
  labels
}: {
  value: string | null;
  onChange: (value: string | null) => void;
  apiKeys: UsageApiKeySummary[];
  labels: Map<string, ApiKeyLabelInfo> | null;
}) {
  const options = useMemo(() => {
    const ids = new Set<string>();
    const list: Array<{ id: string; label: string; revoked: boolean }> = [];
    for (const row of apiKeys) {
      ids.add(row.api_key_id);
      const info = resolveApiKeyLabel(row.api_key_id, labels);
      list.push({ id: row.api_key_id, label: info.displayLabel, revoked: info.revoked });
    }
    if (labels) {
      for (const [id, info] of labels.entries()) {
        if (!ids.has(id) && !info.revoked) {
          ids.add(id);
          list.push({ id, label: info.displayLabel, revoked: false });
        }
      }
    }
    if (value && !ids.has(value)) {
      const info = resolveApiKeyLabel(value, labels);
      list.unshift({ id: value, label: info.displayLabel, revoked: info.revoked });
    }
    return list;
  }, [apiKeys, labels, value]);

  if (options.length === 0) return null;

  return (
    <Select value={value ?? "__all__"} onValueChange={(v) => onChange(v === "__all__" ? null : v)}>
      <SelectTrigger className="h-9 w-[13.5rem] bg-card text-sm" aria-label="Filter by API key">
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        <SelectItem value="__all__">All usage</SelectItem>
        <SelectSeparator />
        <SelectGroup>
          <SelectLabel className="text-xs text-muted-foreground">API keys</SelectLabel>
          {options.map((opt) => (
            <SelectItem key={opt.id} value={opt.id}>
              {opt.label}
            </SelectItem>
          ))}
        </SelectGroup>
      </SelectContent>
    </Select>
  );
}

function ApiKeyTable({
  rows,
  labels,
  selectedApiKeyId,
  onSelect
}: {
  rows: UsageApiKeySummary[];
  labels: Map<string, ApiKeyLabelInfo> | null;
  selectedApiKeyId: string | null;
  onSelect: (apiKeyId: string | null) => void;
}) {
  if (rows.length === 0) return null;
  const totalCredits = rows.reduce((sum, r) => sum + r.credits, 0);
  const maxCredits = rows.reduce((max, r) => Math.max(max, r.credits), 0);

  return (
    <SettingsSection>
      <SectionHeader
        title="By API key"
        description="Billed usage attributed to each API key in this range. Select a key to filter charts and recent requests."
      />
      <div className="-mx-4 overflow-x-auto sm:-mx-6">
        <table className="w-full min-w-[40rem] text-sm">
          <thead>
            <tr className="border-b text-left text-xs text-muted-foreground">
              <th className="px-4 pb-2 font-medium sm:pl-6">API key</th>
              <th className="px-3 pb-2 text-right font-medium">Requests</th>
              <th className="px-3 pb-2 text-right font-medium">Tokens</th>
              <th className="px-3 pb-2 text-right font-medium">Spend</th>
              <th className="w-40 px-4 pb-2 font-medium sm:pr-6">Share</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => {
              const info = resolveApiKeyLabel(row.api_key_id, labels);
              const selected = selectedApiKeyId === row.api_key_id;
              const tokens =
                row.uncached_input_tokens + row.cached_input_tokens + row.output_tokens;
              return (
                <tr
                  key={row.api_key_id}
                  onClick={() => onSelect(selected ? null : row.api_key_id)}
                  className={cn(
                    "cursor-pointer border-b border-border/50 transition-colors last:border-0 hover:bg-muted/40",
                    selected && "bg-primary/5"
                  )}
                >
                  <td className="px-4 py-2.5 sm:pl-6">
                    <span className="inline-flex items-center gap-2 font-medium">
                      <Swatch color={ORIGIN_COLOR.api} />
                      <span>{info.displayLabel}</span>
                      {selected && (
                        <span className="rounded-full bg-primary/15 px-1.5 py-0.5 text-[10px] font-medium text-primary">
                          Filtered
                        </span>
                      )}
                    </span>
                  </td>
                  <td className="px-3 py-2.5 text-right tabular-nums text-muted-foreground">
                    {fmt(row.requests)}
                  </td>
                  <td className="px-3 py-2.5 text-right tabular-nums text-muted-foreground">
                    {fmtCompact(tokens)}
                  </td>
                  <td className="px-3 py-2.5 text-right tabular-nums">
                    <span className="font-medium">{fmtCredits(row.credits)}</span>
                    <span className="ml-1.5 text-xs text-muted-foreground">
                      ({formatUsdFromCredits(row.credits)})
                    </span>
                  </td>
                  <td className="px-4 py-2.5 sm:pr-6">
                    <div className="flex items-center gap-2">
                      <div className="flex-1">
                        <ShareBar value={row.credits} max={maxCredits} color={ORIGIN_COLOR.api} />
                      </div>
                      <span className="w-9 text-right text-xs tabular-nums text-muted-foreground">
                        {fmtPct(row.credits, totalCredits)}
                      </span>
                    </div>
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </SettingsSection>
  );
}

export function UsageExplorer({
  kind,
  range,
  onRangeChange,
  selectedApiKeyId,
  onApiKeyChange,
  apiKeyLabels,
  usage,
  today,
  periodStartDate,
  chart,
  metric,
  setMetric,
  split,
  setSplit
}: {
  kind: UsagePlanKind;
  range: UsageRange;
  onRangeChange: (range: UsageRange) => void;
  selectedApiKeyId: string | null;
  onApiKeyChange: (apiKeyId: string | null) => void;
  apiKeyLabels: Map<string, ApiKeyLabelInfo> | null;
  usage: UsageState;
  today: string;
  periodStartDate: string | null;
  chart: DailyChartData;
  metric: Metric;
  setMetric: (metric: Metric) => void;
  split: Split;
  setSplit: (split: Split) => void;
}) {
  const label = rangeLabel(range, today);
  const data = usage.data;
  const summary = useMemo(() => (data ? summarizeDays(data.days, data.models) : null), [data]);
  const selectedKeyLabel = selectedApiKeyId
    ? resolveApiKeyLabel(selectedApiKeyId, apiKeyLabels).displayLabel
    : null;

  return (
    <>
      <div className="flex flex-wrap items-center justify-between gap-3 pt-2">
        <div>
          <h2 className="text-base font-semibold">Usage in this range</h2>
          <p className="mt-0.5 text-sm text-muted-foreground">
            {selectedKeyLabel ? `${label} · Filtered to ${selectedKeyLabel}` : label}
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {kind !== "free" && (
            <ApiKeyFilterSelect
              value={selectedApiKeyId}
              onChange={onApiKeyChange}
              apiKeys={data?.api_keys ?? []}
              labels={apiKeyLabels}
            />
          )}
          <RangeSelect value={range} onChange={onRangeChange} today={today} />
        </div>
      </div>

      {data && summary ? (
        <div
          className={cn(
            "space-y-6 transition-opacity",
            usage.isPlaceholderData && "pointer-events-none opacity-60"
          )}
          aria-busy={usage.isPlaceholderData || undefined}
        >
          <StatTiles summary={summary} kind={kind} label={label} />
          <DailyChart
            chart={chart}
            kind={kind}
            periodStartDate={periodStartDate}
            metric={metric}
            setMetric={setMetric}
            split={split}
            setSplit={setSplit}
          />
          <ModelTable summary={summary} free={kind === "free"} modelColors={chart.modelColors} />
          {kind !== "free" && (
            <ApiKeyTable
              rows={data.api_keys}
              labels={apiKeyLabels}
              selectedApiKeyId={selectedApiKeyId}
              onSelect={onApiKeyChange}
            />
          )}
        </div>
      ) : usage.isError ? (
        <ErrorBlock message="Couldn't load usage for this range." onRetry={usage.refetch} />
      ) : (
        <SettingsSection>
          <LoadingBlock label="Loading usage..." height={220} />
        </SettingsSection>
      )}
    </>
  );
}
