import SwiftUI

// Preserve unknown values from newer hosts, and leave tool names,
// arguments, output and the contents of agent reports untouched.
struct ActionStatus: View {
  let value: String
  var body: some View {
    switch value {
    case "running", "in_progress": Text("Running")
    case "waiting": Text("Waiting")
    case "pending": Text("Pending")
    case "completed": Text("Completed")
    case "failed": Text("Failed")
    case "cancelled", "canceled": Text("Stopped")
    case "denied": Text("Denied")
    default: Text(verbatim: value)
    }
  }
}

struct ToolDetails: View {
  let report: ToolReport?

  var body: some View {
    List {
      if let report {
        Section {
          if !report.thinking && !report.title.isEmpty {
            Text(verbatim: report.title).font(.chrome(17, emphasis: true))
          }
          if let status = report.status {
            ActionStatus(value: status).foregroundStyle(Color.quietInk)
          }
          if report.shortened {
            Label("Shortened by the host", systemImage: "info.circle").font(.footnote)
          }
          if report.omittedImages > 0 {
            Label {
              if report.omittedImages == 1 {
                Text("The host omitted a tool image.")
              } else {
                Text("The host omitted \(report.omittedImages) tool images.")
              }
            } icon: {
              Image(systemName: "photo")
            }
            .font(.footnote).foregroundStyle(.secondary)
          }
        }
        if let child = report.delegation {
          Section("Agent") {
            HStack {
              Text(verbatim: child.provider.capitalized).font(.chrome(17, emphasis: true))
              Spacer()
              ActionStatus(value: child.status)
            }
            if let model = child.model { Text(verbatim: model) }
            if child.turns == 1 {
              Text("1 turn")
            } else if child.turns > 1 {
              Text("\(child.turns) turns")
            }
            if !child.text.isEmpty { detail(child.text, heading: "Agent report") }
            if let error = child.error { Text(verbatim: error).foregroundStyle(.red) }
          }
          entries("Commands", child.commands)
          entries("Files", child.files)
          entries("Checklist", child.todos)
          entries("Tools", child.tools)
        }
        entries("Tools", report.operations)
        if let input = report.input { entries("Input", [input]) }
        if let result = report.result {
          if report.thinking {
            Section { detail(result, heading: "Thinking") }
          } else {
            entries("Result", [result])
          }
        } else if report.thinking {
          Text("No thinking text was recorded.")
        }
      } else {
        Text("This action is no longer on the current page.").foregroundStyle(.secondary)
      }
    }.workList().navigationTitle(report?.thinking == true ? "Thinking" : "Action details")
  }
  // A single enormous SwiftUI label can render blank. Reuse the file
  // reader for long results without copying the whole report into a row.
  @ViewBuilder private func detail(_ value: String, heading: LocalizedStringKey) -> some View {
    if value.utf8.count > 8192 || value.utf8.count(where: { $0 == 10 }) > 128 {
      NavigationLink {
        CodePreview(text: value).navigationTitle(heading)
      } label: {
        Label("View text", systemImage: "doc.text")
      }
    } else {
      Text(verbatim: value).textSelection(.enabled)
    }
  }

  @ViewBuilder private func entries(_ heading: LocalizedStringKey, _ values: [String]) -> some View
  {
    if !values.isEmpty {
      Section(heading) {
        ForEach(values.indices, id: \.self) { i in
          detail(values[i], heading: heading).font(.workMono).foregroundStyle(Color.ink)
        }
      }
    }
  }
}

struct FullOutput: View {
  let reader: OutputReader
  @State private var report: ToolReport?
  @State private var failed = false

  var body: some View {
    Group {
      if let report {
        ToolDetails(report: report)
      } else if failed {
        ContentUnavailableView(
          "Full output unavailable", systemImage: "doc",
          description: Text("Reopen the task if it changed. Full output is limited to 32 MiB."))
      } else {
        ProgressView("Loading full output…")
      }
    }
    .navigationTitle("Full output")
    .task {
      let result = await reader.read()
      guard !Task.isCancelled else { return }
      report = result
      failed = result == nil
    }
  }
}
