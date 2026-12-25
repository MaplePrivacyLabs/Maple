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
          VStack(alignment: .leading, spacing: 26) {
            HStack {
              Wordmark(width: 138)
              Spacer()
              Menu {
                WorkLanguagePicker().pickerStyle(.inline)
              } label: {
                Label("Language", systemImage: "globe").labelStyle(.iconOnly)
                  .frame(minWidth: 44, minHeight: 44).foregroundStyle(Color.quietInk)
                  .background(Color.sidebar, in: Circle())
              }.accessibilityIdentifier("sign-in-language")
            }
            Text(state.stage == .blocked ? "Restore your account" : "Sign in to Maple Work")
              .font(.chrome(25, emphasis: true)).foregroundStyle(Color.heading)
              .accessibilityAddTraits(.isHeader)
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
                Text("Email").font(.chrome(15, emphasis: true)).foregroundStyle(Color.ink)
                TextField("you@example.com", text: $email)
                  .textContentType(.username).keyboardType(.emailAddress)
                  .textInputAutocapitalization(.never).autocorrectionDisabled()
                  .focused($field, equals: .email).submitLabel(.next)
                  .onSubmit { field = .password }
                  .accessibilityLabel("Email").accessibilityIdentifier("email")
                  .inputSurface(focused: field == .email)
              }
              VStack(alignment: .leading, spacing: 7) {
                Text("Password").font(.chrome(15, emphasis: true)).foregroundStyle(Color.ink)
                SecureField("Password", text: $password)
                  .textContentType(.password).focused($field, equals: .password)
                  .submitLabel(.go).onSubmit(signIn)
                  .accessibilityIdentifier("password")
                  .inputSurface(focused: field == .password)
              }
              StatusMessage(state: state)
            }
            Button(action: signIn) {
              if state.busy { ProgressView().tint(.black) } else { Text("Sign in") }
            }
            .buttonStyle(PrimaryAction()).accessibilityIdentifier("sign-in")
          }
          Label(
            WorkBuild.packagedDev
              ? "Maple Work Dev · Dev accounts only"
              : (state.devRelay
                ? "Dev relay · Test account only" : "Local server · Test account only"),
            systemImage: state.devRelay ? "network" : "desktopcomputer"
          )
          .font(.footnote).foregroundStyle(Color.quietInk)
          .frame(maxWidth: .infinity)
        }
        .frame(maxWidth: 380)
        .padding(.horizontal, 26).padding(.vertical, 28)
        .frame(maxWidth: .infinity, minHeight: scene.size.height)
        .disabled(state.busy)
      }
      .scrollDismissesKeyboard(.interactively)
      .scrollBounceBehavior(.basedOnSize)
      .background(Color.paper.ignoresSafeArea())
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
