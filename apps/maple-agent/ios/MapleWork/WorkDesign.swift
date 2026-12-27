import SwiftUI

// Only the device name and glyph depend on hardware. Window size and
// SwiftUI navigation determine the layout, including on an open iPhone Duo.
@MainActor enum LocalDevice {
  private static let pad = UIDevice.current.userInterfaceIdiom == .pad
  static let symbol = pad ? "ipad" : "iphone"
  static var label: LocalizedStringKey { pad ? "This iPad" : "This iPhone" }
  static var pair: LocalizedStringKey { pad ? "Pair this iPad" : "Pair this iPhone" }
  static var privacy: LocalizedStringKey {
    pad ? "Chat history stays on this iPad." : "Chat history stays on this iPhone."
  }
}

// Cloud and Graphite, from docs/brand.md. Increase Contrast uses the
// system text colors and a stronger outline without changing the layout.
private func workColor(_ light: UInt32, _ dark: UInt32, strong: UIColor? = nil) -> Color {
  Color(
    uiColor: UIColor { traits in
      if traits.accessibilityContrast == .high, let strong {
        return strong.resolvedColor(with: traits)
      }
      let rgb = traits.userInterfaceStyle == .dark ? dark : light
      return UIColor(
        red: CGFloat(rgb >> 16) / 255, green: CGFloat((rgb >> 8) & 255) / 255,
        blue: CGFloat(rgb & 255) / 255, alpha: 1)
    })
}

enum WorkLayout {
  /// Center the header, messages and editor on a common reading column.
  static let conversationWidth: CGFloat = 780
}

extension ShapeStyle where Self == Color {
  static var maple: Color { workColor(0xff9771, 0xff9771) }
  static var workTint: Color { workColor(0xae4018, 0xffa88a, strong: .label) }
  static var workFocus: Color { workColor(0xf67d57, 0xff9771, strong: .label) }
}

extension Color {
  static let paper = Color("WorkPaper")
  static let sidebar = workColor(0xf7f7f9, 0x1e1e24)
  static let surface = workColor(0xffffff, 0x27272e)
  static let inputWell = workColor(0xffffff, 0x1c1c22)
  static let userBubble = workColor(0xe8e8ed, 0x27272e)
  static let codeWell = workColor(0xf7f7f9, 0x141416)
  static let tray = workColor(0xf7f7f9, 0x222228)
  static let workBorder = workColor(0xe8e8ed, 0x3a3a44, strong: .opaqueSeparator)
  static let ink = workColor(0x171717, 0xd1d2dc, strong: .label)
  static let heading = workColor(0x171717, 0xe8e8ed, strong: .label)
  static let displayInk = Color("WorkDisplayInk")
  static let quietInk = workColor(0x62636e, 0xbabccb, strong: .label)
  static let runningDot = workColor(0x8c8d96, 0xbabccb, strong: .label)
  static let finishedDot = workColor(0x189448, 0x4fc298, strong: .label)
  static let accentTile = workColor(0xffe8e0, 0x3a2118)
}

extension Font {
  static func display(_ size: CGFloat = 32) -> Font {
    .custom("Array-Regular", size: size, relativeTo: .largeTitle)
  }

  static func chrome(_ size: CGFloat = 16, emphasis: Bool = false) -> Font {
    .custom(emphasis ? "Manrope-SemiBold" : "Manrope-Medium", size: size, relativeTo: .body)
  }

  static var workMono: Font { .custom("GeistMono-Regular", size: 14, relativeTo: .subheadline) }
}

extension EnvironmentValues {
  @Entry var workNames: [String: String] = [:]
}

struct Wordmark: View {
  var width: CGFloat = 94

  var body: some View {
    Image("MapleWordmark").resizable().scaledToFit().frame(width: width)
      .foregroundStyle(Color.displayInk).accessibilityLabel("Maple")
  }
}

struct PrimaryAction: ButtonStyle {
  @Environment(\.isEnabled) private var enabled
  func makeBody(configuration: Configuration) -> some View {
    configuration.label
      .font(.chrome(17, emphasis: true)).foregroundStyle(.black.opacity(0.88))
      .multilineTextAlignment(.center).padding(.horizontal, 18).padding(.vertical, 12)
      .frame(maxWidth: .infinity, minHeight: 52)
      .background(.maple, in: Capsule())
      .contentShape(Capsule())
      .opacity(!enabled ? 0.5 : configuration.isPressed ? 0.75 : 1)
  }
}

struct PressSurface: ButtonStyle {
  var dimWhenDisabled = true
  @Environment(\.isEnabled) private var enabled
  @Environment(\.accessibilityReduceMotion) private var still
  func makeBody(configuration: Configuration) -> some View {
    configuration.label
      .contentShape(Rectangle())
      .opacity(!enabled && dimWhenDisabled ? 0.5 : configuration.isPressed ? 0.64 : 1)
      .animation(
        still || configuration.isPressed ? nil : .easeOut(duration: 0.14),
        value: configuration.isPressed)
  }
}

extension View {
  /// Use on lists and forms so native selection, swipe actions, row heights
  /// and sheet material still belong to iOS.
  func workList() -> some View {
    scrollContentBackground(.hidden).background(Color.sidebar)
  }

  func workTile(radius: CGFloat = 16) -> some View {
    background(Color.surface, in: RoundedRectangle(cornerRadius: radius))
      .overlay {
        RoundedRectangle(cornerRadius: radius).strokeBorder(Color.workBorder, lineWidth: 0.75)
          .allowsHitTesting(false)
      }
  }
}

extension View {
  func inputSurface(focused: Bool) -> some View {
    modifier(WorkInputSurface(focused: focused))
  }
}

private struct WorkInputSurface: ViewModifier {
  let focused: Bool
  @Environment(\.accessibilityReduceMotion) private var still

  func body(content: Content) -> some View {
    content.padding(.horizontal, 16).padding(.vertical, 10).frame(minHeight: 52)
      .background(focused ? Color.inputWell : Color.sidebar, in: RoundedRectangle(cornerRadius: 16))
      .overlay {
        RoundedRectangle(cornerRadius: 16)
          .strokeBorder(focused ? Color.workFocus : Color.workBorder, lineWidth: 1)
          .animation(still ? nil : .easeOut(duration: 0.14), value: focused).allowsHitTesting(false)
      }
  }
}
