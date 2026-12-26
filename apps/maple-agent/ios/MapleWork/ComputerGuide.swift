import SwiftUI

/// Show how to link the first computer. Once paired, the instructions
/// collapse on the Computers screen and the user's connections take over.
struct ComputerGuide: View {
  static var instructions: some View {
    Text(
      WorkBuild.packagedDev
        ? "Sign in to Maple Work Dev on your computer with the same Dev account. In Settings, open Remote computers and turn on remote access."
        : "Sign in to Maple Work with the same account on your Mac. In Settings, open Remote computers and turn on remote access."
    )
    .font(.subheadline).lineSpacing(3).foregroundStyle(Color.quietInk)
    .fixedSize(horizontal: false, vertical: true)
  }

  var body: some View {
    VStack(spacing: 16) {
      devices.padding(.bottom, 6)
      Text("Connect a computer").font(.display(29))
        .foregroundStyle(Color.displayInk).accessibilityAddTraits(.isHeader)
      Self.instructions.frame(maxWidth: 360)
    }
    .multilineTextAlignment(.center)
    .frame(maxWidth: .infinity)
    .padding(.vertical, 12)
  }

  private var devices: some View {
    ZStack(alignment: .bottomTrailing) {
      VStack(spacing: 0) {
        HStack(spacing: 0) {
          VStack(alignment: .leading, spacing: 6) {
            Wordmark(width: 26).padding(.bottom, 3)
            ForEach([25, 20, 26], id: \.self) { width in
              Capsule().fill(Color.runningDot.opacity(0.32)).frame(width: CGFloat(width), height: 2)
            }
            Spacer()
          }.padding(7).background(Color.tray)
          VStack(spacing: 9) {
            Spacer()
            Image("MapleMark").resizable().scaledToFit().frame(width: 16, height: 16)
              .foregroundStyle(Color.displayInk)
            HStack {
              Spacer()
              Circle().fill(.maple).frame(width: 6, height: 6)
            }.padding(3).frame(width: 60).background(Color.sidebar, in: Capsule())
              .overlay(Capsule().stroke(Color.workBorder))
            Spacer()
          }.frame(width: 82)
        }
        .frame(height: 74)
        .clipShape(RoundedRectangle(cornerRadius: 7))
        .background(Color.paper, in: RoundedRectangle(cornerRadius: 7))
        .overlay(RoundedRectangle(cornerRadius: 7).stroke(Color.displayInk, lineWidth: 2.75))
        Rectangle().fill(Color.displayInk).frame(width: 16, height: 10)
        Capsule().fill(Color.displayInk).frame(width: 39, height: 3)
      }.padding(.trailing, 20).padding(.bottom, 5)
      VStack(spacing: 0) {
        Capsule().frame(width: 14, height: 3)
        Spacer()
        Image("MapleMark").resizable().scaledToFit().frame(width: 16, height: 16).foregroundStyle(
          .workFocus)
        Spacer()
        Capsule().frame(width: 17, height: 2)
      }.foregroundStyle(Color.displayInk)
        .padding(.vertical, 5).frame(width: 36, height: 71)
        .background(Color.surface, in: RoundedRectangle(cornerRadius: 9))
        .overlay(RoundedRectangle(cornerRadius: 9).stroke(Color.displayInk, lineWidth: 2.75))
        .shadow(color: .black.opacity(0.09), radius: 5, x: -3, y: 2)
    }
    .shadow(color: .black.opacity(0.05), radius: 9, y: 4)
    .accessibilityHidden(true)
    .environment(\.layoutDirection, .leftToRight)
  }
}
