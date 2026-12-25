import SwiftUI

struct SignIn: View {
  let state: WorkState
  @Environment(WorkStore.self) private var store
  @State private var email = ""
  @State private var password = ""
  private enum Field { case email, password }
  @FocusState private var field: Field?

  var body: some View {
    GeometryReader { scene in
      ScrollView {
        VStack(alignment: .leading, spacing: 24) {
          VStack(alignment: .leading, spacing: 14) {
            HStack {
              Image("MapleWordmark").resizable().scaledToFit().frame(width: 158)
                .accessibilityLabel("Maple")
              Spacer()
              Menu {
                WorkLanguagePicker().pickerStyle(.inline)
              } label: {
                Label("Language", systemImage: "globe").labelStyle(.iconOnly)
                  .frame(minWidth: 44, minHeight: 44)
              }.accessibilityIdentifier("sign-in-language")
            }
            Text(state.stage == .blocked ? "Restore your account" : "Sign in to Maple Work")
              .font(.title2.weight(.semibold))
          }

          if state.stage == .blocked {
            StatusMessage(state: state)
            if state.issue != .clearFailed {
              Button("Try again") { store.send(.restore, from: state) }.buttonStyle(PrimaryAction())
            }
            Button("Sign out", role: .destructive) { store.send(.signOut, from: state) }
              .frame(maxWidth: .infinity)
          } else {
            VStack(alignment: .leading, spacing: 16) {
              VStack(alignment: .leading, spacing: 7) {
                Text("Email").font(.subheadline.weight(.medium))
                TextField("you@example.com", text: $email)
                  .textContentType(.username).keyboardType(.emailAddress)
                  .textInputAutocapitalization(.never).autocorrectionDisabled()
                  .focused($field, equals: .email).submitLabel(.next)
                  .onSubmit { field = .password }
                  .accessibilityLabel("Email").accessibilityIdentifier("email")
                  .inputSurface()
              }
              VStack(alignment: .leading, spacing: 7) {
                Text("Password").font(.subheadline.weight(.medium))
                SecureField("Password", text: $password)
                  .textContentType(.password).focused($field, equals: .password)
                  .submitLabel(.go).onSubmit(signIn)
                  .accessibilityIdentifier("password")
                  .inputSurface()
              }
              StatusMessage(state: state)
            }
            Button(action: signIn) {
              if state.busy { ProgressView().tint(.black) } else { Text("Sign in") }
            }
            .buttonStyle(PrimaryAction()).accessibilityIdentifier("sign-in")
          }
          Label(
            state.devRelay ? "Dev relay · Test account only" : "Local server · Test account only",
            systemImage: state.devRelay ? "network" : "desktopcomputer"
          )
          .font(.footnote).foregroundStyle(.secondary)
          .frame(maxWidth: .infinity)
        }
        .frame(maxWidth: 380)
        .padding(.horizontal, 26).padding(.vertical, 28)
        .frame(maxWidth: .infinity, minHeight: scene.size.height)
        .disabled(state.busy)
      }
      .scrollDismissesKeyboard(.interactively)
      .scrollBounceBehavior(.basedOnSize)
    }
  }

  private func signIn() {
    guard !state.busy, store.send(.signIn(email: email, password: password), from: state) else {
      return
    }
    field = nil
    password.removeAll()
  }
}

extension View {
  func inputSurface() -> some View {
    self.padding(.horizontal, 15).frame(minHeight: 50)
      .background(
        Color(uiColor: .secondarySystemBackground), in: RoundedRectangle(cornerRadius: 14))
  }
}
