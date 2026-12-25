import SwiftUI

struct ToolDetails: View {
  let report: ToolReport?

  var body: some View {
    List {
      if let report {
        Section {
          if !report.title.isEmpty { Text(verbatim: report.title).font(.headline) }
          if let status = report.status { Text(verbatim: status).foregroundStyle(.secondary) }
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
              Text(verbatim: child.provider.capitalized).font(.headline)
              Spacer()
              Text(verbatim: child.status)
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
        if let input = report.input { entries("Input", [input]) }
        if let result = report.result { entries("Result", [result]) }
      } else {
        Text("This action is no longer on the current page.").foregroundStyle(.secondary)
      }
    }.navigationTitle("Action details")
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
          detail(values[i], heading: heading).font(.footnote.monospaced())
        }
      }
    }
  }
}
