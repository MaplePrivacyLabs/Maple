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
            if !child.text.isEmpty { Text(verbatim: child.text).textSelection(.enabled) }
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
  @ViewBuilder private func entries(_ heading: LocalizedStringKey, _ values: [String]) -> some View
  {
    if !values.isEmpty {
      Section(heading) {
        ForEach(values.indices, id: \.self) { i in
          Text(verbatim: values[i]).font(.footnote.monospaced()).textSelection(.enabled)
        }
      }
    }
  }
}
