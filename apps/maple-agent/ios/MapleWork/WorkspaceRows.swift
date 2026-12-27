import SwiftUI

struct WorkspaceDisclosure: View {
  let title: Text
  let icon: String
  let expanded: Bool
  let toggle: () -> Void

  var body: some View {
    let project = icon == "folder"
    Button(action: toggle) {
      HStack(spacing: 9) {
        Image(systemName: icon)
          .font(.system(size: project ? 16 : 19, weight: .medium))
          .foregroundStyle(icon == LocalDevice.symbol ? Color.workTint : Color.quietInk)
          .frame(width: 23).accessibilityHidden(true)
        title.font(.chrome(project ? 15 : 17, emphasis: true))
          .foregroundStyle(Color.heading).multilineTextAlignment(.leading).lineLimit(2)
        Image(systemName: "chevron.right")
          .font(.caption2.weight(.bold)).foregroundStyle(Color.quietInk)
          .rotationEffect(.degrees(expanded ? 90 : 0)).accessibilityHidden(true)
        Spacer(minLength: 0)
      }
      .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
    }
    .buttonStyle(PressSurface())
    .accessibilityValue(expanded ? "Expanded" : "Collapsed")
  }
}

struct WorkspacePlus: View {
  let label: LocalizedStringKey
  var pending = false
  let action: () -> Void

  var body: some View {
    Button(action: action) {
      Group {
        if pending {
          ProgressView().controlSize(.small)
        } else {
          Image(systemName: "plus").font(.system(size: 17, weight: .medium)).foregroundStyle(
            Color.ink)
        }
      }
      .frame(width: 44, height: 44)
    }
    .accessibilityLabel(label).buttonStyle(PressSurface())
  }
}

struct WorkspaceRow: View {
  let title: Text
  var icon = "bubble.left"
  var selected = false
  var draft = false
  var kind: ActivityKind?
  var pending = false
  @Environment(\.dynamicTypeSize) private var size

  var body: some View {
    HStack(spacing: 9) {
      Image(systemName: icon).font(.system(size: 14))
        .foregroundStyle(selected ? Color.workTint : Color.quietInk)
        .frame(width: 23).accessibilityHidden(true)
      let content =
        size.isAccessibilitySize
        ? AnyLayout(VStackLayout(alignment: .leading, spacing: 2))
        : AnyLayout(HStackLayout(spacing: 9))
      content {
        title.font(.chrome(15, emphasis: selected)).foregroundStyle(
          selected ? Color.heading : Color.ink
        )
        .lineLimit(size.isAccessibilitySize ? 3 : 1).multilineTextAlignment(.leading)
        .frame(maxWidth: .infinity, alignment: .leading)
        if pending {
          ProgressView().controlSize(.small)
        } else if let kind {
          WorkspaceStatus(kind: kind)
        } else if draft {
          Text("Draft").font(.caption.weight(.medium)).foregroundStyle(Color.workTint)
        }
      }.padding(.vertical, size.isAccessibilitySize ? 7 : 0)
    }
    .frame(minHeight: 44)
    .padding(.horizontal, 10)
    .background(selected ? Color.userBubble : .clear, in: RoundedRectangle(cornerRadius: 13))
    .padding(.leading, 8)
    .accessibilityAddTraits(selected ? .isSelected : [])
  }
}

struct WorkspaceMore: View {
  let title: LocalizedStringKey
  var selected = false

  var body: some View {
    HStack(spacing: 6) {
      Text(title).font(.chrome(14, emphasis: true))
      Image(systemName: "chevron.right").font(.caption2.weight(.semibold))
        .accessibilityHidden(true)
    }
    .foregroundStyle(selected ? Color.workTint : Color.quietInk).padding(.leading, 50)
    .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
    .accessibilityAddTraits(selected ? .isSelected : [])
  }
}

struct WorkspaceStatus: View {
  let kind: ActivityKind
  @Environment(\.dynamicTypeSize) private var size

  var body: some View {
    Group {
      switch kind {
      case .permission, .question:
        HStack(spacing: 5) {
          Image(systemName: kind.symbol)
          if size < .xxLarge { Text("Review") }
        }
        .font(.caption.weight(.semibold)).foregroundStyle(Color.workTint)
        .padding(.horizontal, 8).padding(.vertical, 5).background(Color.accentTile, in: Capsule())
      case .working:
        HStack(spacing: 5) {
          Image(systemName: "waveform").foregroundStyle(Color.finishedDot)
          if size < .xxLarge { Text("Running").foregroundStyle(Color.quietInk) }
        }.font(.caption.weight(.medium))
      case .completed, .failed:
        Image(systemName: kind.symbol).font(.caption).foregroundStyle(kind.color)
      }
    }
    .frame(minHeight: 44)
    .accessibilityElement(children: .ignore).accessibilityLabel(kind.title)
  }
}
