// Disposable harness for the live passkey trial. It imports the SDK source so
// the trial exercises this checkout's code without publishing a build.
import {
  fetchSignUp,
  finishPasskeyLogin,
  finishPasskeyRegistration,
  loginV2,
  setApiUrl,
  startPasskeyRegistration,
  type PasskeyRegistrationResult
} from "../../src/lib/api";
import {
  decodePasskeyCreationOptions,
  decodePasskeyRequestOptions,
  encodePasskeyAssertion,
  encodePasskeyRegistration
} from "../../src/lib/webauthn";

// The Maple project seeded into every Local OpenSecret database.
const LOCAL_MAPLE_CLIENT_ID = "ba5a14b5-d915-47b1-b7b1-afda52bc5fc6";

// Authenticator data starts with a 32-byte RP ID hash, then one flags byte.
const FLAGS_OFFSET = 32;
const FLAG_USER_PRESENT = 0x01;
const FLAG_USER_VERIFIED = 0x04;
const FLAG_BACKUP_ELIGIBLE = 0x08;
const FLAG_BACKUP_STATE = 0x10;

type AuthenticatorFlags = {
  up: boolean;
  uv: boolean;
  backup_eligible: boolean;
  backup_state: boolean;
};

function input(id: string): HTMLInputElement {
  return document.getElementById(id) as HTMLInputElement;
}

const apiUrlInput = input("api-url");
const clientIdInput = input("client-id");
const emailInput = input("email");
const passwordInput = input("password");
const authenticatorInput = input("authenticator");
const log = document.getElementById("log") as HTMLPreElement;

apiUrlInput.value = import.meta.env.VITE_OPEN_SECRET_API_URL ?? "";
clientIdInput.value = LOCAL_MAPLE_CLIENT_ID;

let lastRegistration: PasskeyRegistrationResult | undefined;

function show(title: string, details: Record<string, unknown>): void {
  log.textContent = `${title}\n${JSON.stringify(details, null, 2)}`;
}

function flagsOf(authenticatorData: ArrayBuffer): AuthenticatorFlags {
  const flags = new Uint8Array(authenticatorData)[FLAGS_OFFSET];
  return {
    up: (flags & FLAG_USER_PRESENT) !== 0,
    uv: (flags & FLAG_USER_VERIFIED) !== 0,
    backup_eligible: (flags & FLAG_BACKUP_ELIGIBLE) !== 0,
    backup_state: (flags & FLAG_BACKUP_STATE) !== 0
  };
}

function configure(): void {
  setApiUrl(apiUrlInput.value.trim());
}

async function signUp(): Promise<void> {
  configure();
  const account = await fetchSignUp(
    emailInput.value,
    passwordInput.value,
    "",
    clientIdInput.value.trim()
  );
  show("Account created and signed in.", { user_id: account.id });
}

async function registerPasskey(): Promise<void> {
  configure();
  const login = await loginV2(emailInput.value, passwordInput.value, clientIdInput.value.trim());
  if (login.status === "passkey_required") {
    show("This account already has a passkey. Use step 3, or create a new account.", {});
    return;
  }

  const label = authenticatorInput.value.trim() || "Trial passkey";
  const start = await startPasskeyRegistration(passwordInput.value, label);
  const credential = (await navigator.credentials.create({
    publicKey: decodePasskeyCreationOptions(start.public_key_options)
  })) as PublicKeyCredential | null;
  if (!credential) throw new Error("The browser returned no credential.");

  lastRegistration = await finishPasskeyRegistration(
    start.challenge_id,
    encodePasskeyRegistration(credential)
  );
  const { passkey, user_verified } = lastRegistration;
  show("Passkey registered.", {
    cose_alg: passkey.cose_alg,
    user_verified,
    backup_eligible: passkey.backup_eligible,
    backup_state: passkey.backup_state,
    transports: passkey.transports,
    authenticator_attachment: credential.authenticatorAttachment
  });
}

async function signInWithPasskey(): Promise<void> {
  configure();
  const login = await loginV2(emailInput.value, passwordInput.value, clientIdInput.value.trim());
  if (login.status === "authenticated") {
    show("Signed in with the password alone: this account has no passkey yet. Use step 2.", {});
    return;
  }

  const credential = (await navigator.credentials.get({
    publicKey: decodePasskeyRequestOptions(login.public_key_options)
  })) as PublicKeyCredential | null;
  if (!credential) throw new Error("The browser returned no credential.");

  const assertion = encodePasskeyAssertion(credential);
  const account = await finishPasskeyLogin(login.challenge_id, assertion);
  const response = credential.response as AuthenticatorAssertionResponse;
  const flags = flagsOf(response.authenticatorData);
  const registration = lastRegistration?.passkey;
  const matrixRow = [
    authenticatorInput.value.trim() || "?",
    navigator.userAgent,
    registration?.cose_alg ?? "(registered earlier)",
    lastRegistration?.user_verified ?? "?",
    flags.uv,
    flags.backup_eligible,
    flags.backup_state
  ].join(" | ");
  show("Signed in with password + passkey.", {
    user_id: account.id,
    login_flags: flags,
    matrix_row: `| ${matrixRow} |`
  });
}

function describeError(error: unknown): string {
  if (error instanceof Error) return `${error.name}: ${error.message}`;
  return String(error);
}

function bind(id: string, action: () => Promise<void>): void {
  document.getElementById(id)!.addEventListener("click", () => {
    show("Working...", {});
    action().catch((error: unknown) => show("Failed.", { error: describeError(error) }));
  });
}

bind("sign-up", signUp);
bind("register", registerPasskey);
bind("login", signInWithPasskey);
