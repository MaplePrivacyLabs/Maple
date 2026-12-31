import SafariServices
import SwiftUI

struct SignIn: View {
  let state: WorkState
  @Environment(WorkStore.self) private var store
  @Environment(\.locale) private var locale
  @State private var registering = false
  @State private var email = ""
  @State private var password = ""
  @State private var confirmation = ""
  @State private var attempt: BrowserSignIn?
  @State private var page: LoginPage?
  private enum Field { case email, password, confirmation }
  @FocusState private var field: Field?

  var body: some View {
    GeometryReader { scene in
      ScrollView {
        VStack(alignment: .leading, spacing: 20) {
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
          Text(title).font(.chrome(25, emphasis: true)).foregroundStyle(Color.heading)
            .accessibilityAddTraits(.isHeader)
          if state.stage == .blocked {
            StatusMessage(state: state)
            if state.issue != .clearFailed {
              Button("Try again") { store.send(.restore, from: state) }.buttonStyle(PrimaryAction())
            }
            Button("Sign out", role: .destructive) { store.send(.signOut, from: state) }
              .frame(maxWidth: .infinity)
          } else {
            credentials.disabled(state.busy)
            if attempt != nil {
              HStack {
                ProgressView()
                Text("Waiting for browser…").font(.subheadline)
                Spacer()
                Button("Cancel", action: cancelBrowser)
              }
            } else {
              actions.disabled(state.busy)
            }
          }
          Label(
            WorkBuild.packagedDev
              ? "Maple Work Dev · Dev accounts only"
              : (state.devRelay
                ? "Dev relay · Test account only" : "Local server · Test account only"),
            systemImage: state.devRelay ? "network" : "desktopcomputer"
          )
          .font(.footnote).foregroundStyle(Color.quietInk).frame(maxWidth: .infinity)
        }
        .frame(maxWidth: 380)
        .padding(.horizontal, 26).padding(.vertical, 28)
        .frame(maxWidth: .infinity, minHeight: scene.size.height)
        .disabled(state.busy && attempt == nil)
      }
      .scrollDismissesKeyboard(.interactively)
      .scrollBounceBehavior(.basedOnSize)
      .background(Color.paper.ignoresSafeArea())
    }
    .sheet(item: $page, onDismiss: cancelBrowser) { link in
      LoginBrowser(url: link.url).ignoresSafeArea()
    }
    .task(id: attempt.map(ObjectIdentifier.init)) {
      guard let pending = attempt else { return }
      guard let value = await pending.startUrl(), !Task.isCancelled, attempt === pending,
        let url = URL(string: value), url.scheme == "https", url.host == "auth-dev.maple.ai",
        url.path == "/agent/start"
      else {
        if attempt === pending { cancelBrowser() }
        return
      }
      page = LoginPage(url: url)
    }
    .onChange(of: state.busy) { _, busy in if !busy { cancelBrowser() } }
    .onDisappear { cancelBrowser() }
  }

  private var title: LocalizedStringKey {
    if state.stage == .blocked { return "Restore your account" }
    return registering ? "Create your Maple account" : "Sign in to Maple Work"
  }

  private var credentials: some View {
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
          .textContentType(registering ? .newPassword : .password)
          .focused($field, equals: .password)
          .submitLabel(registering ? .next : .go)
          .onSubmit {
            if registering { field = .confirmation } else { submit() }
          }
          .accessibilityIdentifier("password")
          .inputSurface(focused: field == .password)
        if registering {
          Text("Use 8 to 64 characters.").font(.footnote).foregroundStyle(Color.quietInk)
        }
      }
      if registering {
        VStack(alignment: .leading, spacing: 7) {
          Text("Confirm password").font(.chrome(15, emphasis: true)).foregroundStyle(Color.ink)
          SecureField("Confirm password", text: $confirmation)
            .textContentType(.newPassword).focused($field, equals: .confirmation)
            .submitLabel(.go).onSubmit(submit).accessibilityIdentifier("confirmation")
            .inputSurface(focused: field == .confirmation)
        }
      }
      StatusMessage(state: state)
    }
  }

  @ViewBuilder private var actions: some View {
    VStack(spacing: 6) {
      Button(action: submit) {
        if state.busy {
          ProgressView().tint(.black)
        } else if registering {
          Text("Create account")
        } else {
          Text("Sign in")
        }
      }
      .buttonStyle(PrimaryAction())
      .accessibilityIdentifier(registering ? "register" : "sign-in")
      Button {
        clearSecrets()
        withAnimation(.easeOut(duration: 0.18)) { registering.toggle() }
      } label: {
        if registering { Text("I already have an account") } else { Text("Create an account") }
      }
      .font(.chrome(15, emphasis: true)).foregroundStyle(Color.heading)
      .frame(minHeight: 44).accessibilityIdentifier("switch-auth")
    }
    if state.devRelay {
      VStack(spacing: 14) {
        HStack(spacing: 10) {
          Rectangle().frame(height: 1).opacity(0.22)
          Text("Or continue with").font(.footnote).fixedSize()
          Rectangle().frame(height: 1).opacity(0.22)
        }.foregroundStyle(Color.quietInk)
        ViewThatFits(in: .horizontal) {
          HStack(spacing: 9) { providers }
          VStack(spacing: 8) { providers }
        }
      }
    }
  }

  @ViewBuilder private var providers: some View {
    provider(.apple, "Apple")
    provider(.google, "Google")
    provider(.github, "GitHub")
  }

  private func provider(_ provider: SignInProvider, _ name: String) -> some View {
    Button {
      let login = browserSignIn(
        provider: provider, locale: locale.language.languageCode?.identifier ?? "en")
      guard store.send(.browser(login: login), from: state) else {
        login.cancel()
        return
      }
      clearSecrets()
      attempt = login
    } label: {
      HStack(spacing: 5) {
        if provider == .apple { Image(systemName: "apple.logo").accessibilityHidden(true) }
        Text(verbatim: name)
      }
      .font(.chrome(15, emphasis: true)).fixedSize()
      .padding(.horizontal, 12).frame(maxWidth: .infinity, minHeight: 46)
      .background(Color.sidebar, in: Capsule())
      .foregroundStyle(Color.heading)
    }
    .accessibilityIdentifier("oauth-\(name.lowercased())")
  }

  private func cancelBrowser() {
    attempt?.cancel()
    attempt = nil
    page = nil
  }

  private func clearSecrets() {
    field = nil
    password.removeAll()
    confirmation.removeAll()
  }

  private func submit() {
    let intent: Intent =
      registering
      ? .register(email: email, password: password, confirmation: confirmation)
      : .signIn(email: email, password: password)
    if !state.busy, store.send(intent, from: state) { clearSecrets() }
  }
}

private struct LoginPage: Identifiable {
  let id = UUID()
  let url: URL
}

/// Browser and web credentials remain in Safari's process. The native return
/// goes to the one-shot Rust listener, never a general URL handler.
private struct LoginBrowser: UIViewControllerRepresentable {
  let url: URL
  @Environment(\.dismiss) var dismiss

  func makeCoordinator() -> Coordinator { Coordinator(dismiss: dismiss) }

  func makeUIViewController(context: Context) -> SFSafariViewController {
    let browser = SFSafariViewController(url: url)
    browser.delegate = context.coordinator
    browser.dismissButtonStyle = .cancel
    return browser
  }

  func updateUIViewController(_ controller: SFSafariViewController, context: Context) {}

  @MainActor final class Coordinator: NSObject, @MainActor SFSafariViewControllerDelegate {
    let dismiss: DismissAction
    init(dismiss: DismissAction) { self.dismiss = dismiss }
    func safariViewControllerDidFinish(_ controller: SFSafariViewController) { dismiss() }
  }
}
