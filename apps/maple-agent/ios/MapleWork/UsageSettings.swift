import Charts
import SwiftUI

private enum UsageDates {
  // Billing keys are Gregorian days in the device's time zone. Do not
  // parse them as midnight UTC and shift them into the previous day.
  private static var calendar: Calendar { Calendar(identifier: .gregorian) }

  static func day(_ key: String) -> Date? {
    let fields = key.split(separator: "-").compactMap { Int($0) }
    guard fields.count == 3 else { return nil }
    return calendar.date(
      from: DateComponents(year: fields[0], month: fields[1], day: fields[2], hour: 12))
  }

  static func instant(_ raw: String) -> Date? {
    (try? Date(raw, strategy: .iso8601))
      ?? (try? Date(raw, strategy: .iso8601.time(includingFractionalSeconds: true))) ?? day(raw)
  }

  struct Month: Identifiable {
    let id: String
    let date: Date
    let current: Bool
  }

  static var months: [Month] {
    let today = Date.now
    return (0...12).compactMap { offset in
      guard let date = calendar.date(byAdding: .month, value: -offset, to: today) else {
        return nil
      }
      let year = calendar.component(.year, from: date)
      let month = calendar.component(.month, from: date)
      return Month(id: String(format: "%04d-%02d", year, month), date: date, current: offset == 0)
    }
  }
}

struct UsageSettings: View {
  let service: AccountServices
  @State private var month = ""
  @State private var data: UsageScreen?
  @State private var loading = true
  @State private var retry = 0
  @State private var request = UUID()
  @Environment(\.timeZone) private var zone

  var body: some View {
    List {
      if let plan = data?.plan {
        PlanSection(plan: plan, service: service)
      } else if !loading {
        Section { SettingsProblem(message: "Couldn’t load your plan.") { retry += 1 } }
      }
      Section("Activity") {
        Picker("Period", selection: $month) {
          Text("Last 30 days").tag("")
          ForEach(UsageDates.months) { option in
            if option.current {
              Text("This month").tag(option.id)
            } else {
              Text(option.date, format: .dateTime.month(.wide).year()).tag(option.id)
            }
          }
        }.accessibilityIdentifier("usage-period")
        if loading {
          ProgressView("Loading usage…")
        } else if let report = data?.report {
          if let start = UsageDates.day(report.start), let end = UsageDates.day(report.end) {
            HStack {
              Text(start, style: .date)
              Text(verbatim: "–")
              Text(end, style: .date)
            }.font(.caption).foregroundStyle(.secondary)
          }
          UsageNumbers(total: report.total).monospacedDigit()
          if report.included > 0 || report.extra > 0 {
            LabeledContent("Plan credits used") { CreditValue(report.included) }
            LabeledContent("Extra credits used") { CreditValue(report.extra) }
          }
        } else {
          SettingsProblem(message: "Couldn’t load usage for this period.") { retry += 1 }
        }
      }
      if let report = data?.report, !loading {
        if report.days.isEmpty {
          Section { Text("No activity in this period.").foregroundStyle(.secondary) }
        } else {
          DailyUsage(report: report)
          Section("By model") {
            ForEach(report.models, id: \.key) { row in
              UsageBreakdown(row: row, app: false)
            }
          }
          Section("By app") {
            ForEach(report.apps, id: \.key) { row in
              UsageBreakdown(row: row, app: true)
            }
          }
        }
      }
    }.workList().privacySensitive()
      .navigationTitle("Usage and billing")
      .refreshable { await load() }
      .task(id: [month, zone.identifier, String(retry)]) { await load() }
  }

  private func load() async {
    let id = UUID()
    request = id
    loading = true
    let answer = await service.usage(month: month.isEmpty ? nil : month, timeZone: zone.identifier)
    guard id == request, !Task.isCancelled else { return }
    data = answer
    loading = false
  }
}

private struct PlanSection: View {
  let plan: PlanSummary
  let service: AccountServices
  @Environment(\.openURL) private var openURL
  @State private var confirm = false
  @State private var opening = false
  @State private var failed = false
  @State private var portalTask: Task<Void, Never>?

  var body: some View {
    Section("Plan") {
      LabeledContent {
        status.foregroundStyle(.secondary)
      } label: {
        if let name = plan.plan {
          Text(verbatim: name).font(.chrome(18, emphasis: true)).foregroundStyle(Color.heading)
        } else {
          Text("Subscription")
        }
      }.accessibilityIdentifier("billing-plan")
      if let percent = plan.percent {
        VStack(alignment: .leading, spacing: 6) {
          ProgressView(value: Double(percent), total: 100) {
            Text("Allowance used")
          } currentValueLabel: {
            Text(Double(percent) / 100, format: .percent)
          }
          if let used = plan.used, let total = plan.limit {
            Text("\(used,format:.number) of \(total,format:.number) credits")
              .font(.footnote).foregroundStyle(.secondary)
          }
        }
      } else if let remaining = plan.chatsRemaining, remaining >= 0 {
        LabeledContent("Chats remaining") { Text(remaining, format: .number) }
      }
      if let reset = plan.reset.flatMap(UsageDates.instant) {
        LabeledContent("Resets") { Text(reset, style: .date) }
      }
      if let balance = plan.extraCredits {
        LabeledContent("Extra credits") { Text(balance, format: .number) }
      }
      if let end = plan.periodEnd {
        LabeledContent("Period ends") {
          Text(Date(timeIntervalSince1970: TimeInterval(end)), style: .date)
        }
      }
      if let provider = plan.provider {
        LabeledContent("Billed through") {
          switch provider {
          case "stripe": Text(verbatim: "Stripe")
          case "zaprite": Text(verbatim: "Zaprite")
          case "subscription_pass": Text("Subscription pass")
          default: Text(verbatim: provider)
          }
        }
      }
      if plan.portal {
        Button("Manage billing", systemImage: "arrow.up.right.square") { confirm = true }
          .disabled(opening)
        if opening { ProgressView("Opening billing…") }
        if failed { Text("Couldn’t open the billing portal. Try again.").foregroundStyle(.red) }
      }
    }
    .confirmationDialog(
      "Open your Stripe billing portal in the browser?", isPresented: $confirm,
      titleVisibility: .visible
    ) {
      Button("Open billing portal", action: openPortal)
      Button("Cancel", role: .cancel) {}
    }
    .onDisappear { portalTask?.cancel() }
  }

  private var status: Text {
    switch plan.status {
    case "active": Text("Active")
    case "trialing": Text("Trial")
    case "canceled", "cancelled": Text("Canceled")
    case "past_due": Text("Past due")
    case "unpaid": Text("Unpaid")
    case "paused": Text("Paused")
    case "incomplete": Text("Incomplete")
    case let value?: Text(verbatim: value)
    case nil: plan.subscribed ? Text("Subscribed") : Text("No subscription")
    }
  }

  private func openPortal() {
    guard !opening else { return }
    opening = true
    failed = false
    portalTask = Task {
      defer { opening = false }
      guard let link = await service.billingPortal(confirmed: true), let url = URL(string: link)
      else {
        failed = true
        return
      }
      guard !Task.isCancelled else { return }
      openURL(url) { accepted in failed = !accepted }
    }
  }
}

private struct CreditValue: View {
  let amount: Double
  init(_ amount: Double) { self.amount = amount }

  var body: some View {
    Text(amount, format: .number.precision(.fractionLength(0...4)))
      .monospacedDigit()
  }
}

private struct UsageNumbers: View {
  let total: UsageTotal

  var body: some View {
    LabeledContent("Requests") { Text(total.requests, format: .number) }
      .accessibilityIdentifier("usage-requests")
    LabeledContent("Credits") { CreditValue(total.credits) }
    LabeledContent("Uncached input tokens") { Text(total.input, format: .number) }
    LabeledContent("Cached input tokens") {
      if total.cachedReported { Text(total.cached, format: .number) } else { Text("Not reported") }
    }
    LabeledContent("Output tokens") { Text(total.output, format: .number) }
  }
}

private struct UsageBreakdown: View {
  let row: UsageGroup
  let app: Bool

  private var name: Text {
    if !app { return row.label.isEmpty ? Text("Unknown model") : Text(verbatim: row.label) }
    switch row.key {
    case "chat": return Text(verbatim: "Maple Chat")
    case "work": return Text(verbatim: "Maple Work")
    case "proxy": return Text(verbatim: "Maple Proxy")
    case "api": return Text("API keys")
    default: return Text(verbatim: row.label)
    }
  }

  var body: some View {
    DisclosureGroup {
      if !app && row.label != row.key {
        Text(verbatim: row.key).font(.workMono).textSelection(.enabled)
      }
      UsageNumbers(total: row.total).monospacedDigit()
    } label: {
      VStack(alignment: .leading, spacing: 5) {
        name.font(.chrome(16, emphasis: true)).lineLimit(3)
        HStack(spacing: 4) {
          Text("Credits")
          CreditValue(row.total.credits)
        }.font(.caption).foregroundStyle(.secondary)
      }
    }
    .accessibilityIdentifier(app ? "usage-app" : "usage-model")
  }
}

private struct DailyUsage: View {
  let report: UsageReport
  @State private var metric = Metric.requests
  @State private var selected: Date?

  private enum Metric: Hashable, CaseIterable {
    case requests, credits, tokens
    var name: LocalizedStringKey {
      switch self {
      case .requests: "Requests"
      case .credits: "Credits"
      case .tokens: "Tokens"
      }
    }
    func reading(_ row: UsageTotal) -> Double {
      switch self {
      case .requests: Double(row.requests)
      case .credits: row.credits
      case .tokens: Double(row.input) + Double(row.cached) + Double(row.output)
      }
    }
  }

  private struct Day: Identifiable {
    let date: Date
    let total: UsageTotal
    var id: Date { date }
  }

  private var days: [Day] {
    report.days.compactMap { row in
      UsageDates.day(row.key).map { Day(date: $0, total: row.total) }
    }
  }

  var body: some View {
    let values = days
    if let first = values.first, let last = values.last {
      let initial = UsageDates.day(report.start) ?? first.date
      let end = UsageDates.day(report.end) ?? last.date
      let start = Calendar.current.startOfDay(for: min(initial, first.date))
      let finish =
        Calendar.current.date(
          byAdding: .day, value: 1, to: Calendar.current.startOfDay(for: max(end, last.date)))
        ?? end
      Section("Daily usage") {
        Picker("Measure", selection: $metric) {
          ForEach(Metric.allCases, id: \.self) { value in Text(value.name).tag(value) }
        }.pickerStyle(.segmented).accessibilityIdentifier("usage-measure")
        Chart(values) { day in
          BarMark(
            x: .value("Day", day.date, unit: .day),
            y: .value(Text(metric.name), metric.reading(day.total))
          ).cornerRadius(3).foregroundStyle(Color.workTint)
            .opacity(
              selected.map { Calendar.current.isDate(day.date, inSameDayAs: $0) ? 1 : 0.54 } ?? 1)
        }
        .chartXSelection(value: $selected)
        .chartXScale(domain: start...finish)
        .chartXAxis {
          AxisMarks(values: .automatic(desiredCount: 4)) { _ in
            AxisValueLabel(format: .dateTime.month(.abbreviated).day())
          }
        }
        .frame(height: 145).accessibilityIdentifier("usage-graph")
        if let selected {
          LabeledContent {
            if let day = values.first(where: {
              Calendar.current.isDate($0.date, inSameDayAs: selected)
            }) {
              Text(metric.reading(day.total), format: .number.precision(.fractionLength(0...4)))
            } else {
              Text("No activity")
            }
          } label: {
            Text(selected, style: .date)
          }.font(.footnote)
        }
      }
    }
  }
}
