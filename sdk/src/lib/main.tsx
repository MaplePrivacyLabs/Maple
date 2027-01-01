import {
  clearUserCredentialsForSignOut,
  PasswordResetSignInChangedError
} from "./credentialIdentity";
import React, { createContext, useState, useEffect, useRef } from "react";
import * as api from "./api";
import { createCustomFetch } from "./ai";
import type { ClientApp } from "./clientApp";
import type { ClientPlatform } from "./clientPlatform";
import type { Model } from "./api";
import { authenticate } from "./attestation";
import {
  parseAttestationForView,
  AWS_ROOT_CERT_DER,
  EXPECTED_ROOT_CERT_HASH,
  ParsedAttestationView
} from "./attestationForView";
import type { Attestation, AttestationDocument } from "./attestation";
import type { LoginResponse, ThirdPartyTokenResponse, DocumentResponse } from "./api";
import { PcrConfig } from "./pcr";
import type { PasskeyAssertionCredentialJSON } from "./webauthn";
import {
  readTransportV2Credentials,
  snapshotTransportV2Auth,
  subscribeTransportV2AuthInvalidation,
  transportV2ProfilePublicationDecision
} from "./transportV2/auth";
import { getTransportV2PublicAttestation, transportV2Runtime } from "./transportV2/runtime";
import {
  snapshotTransportV2AuthorityScope,
  transportV2AuthRuntime
} from "./transportV2/authRuntime";

const DEFAULT_PCR_CONFIG: PcrConfig = { environment: "production" };

export type OpenSecretAuthState = {
  loading: boolean;
  user?: api.UserResponse;
};

/** How a password reset through the provider ended. The password changed in every case. */
export type PasswordResetOutcome =
  /** The reset account is signed in with the new password. */
  | { status: "signed_in" }
  /** The account kept its passkeys: sign in with the new password and a passkey. */
  | { status: "passkey_login_required" }
  /** The reset removed the account's passkeys: sign in with the new password. */
  | { status: "sign_in_required" }
  /**
   * The sign-in changed while the reset was in flight, so the session it
   * issued was discarded and the current sign-in kept: sign in to `userId`
   * with the new password.
   */
  | { status: "sign_in_changed"; userId: string };

export type OpenSecretContextType = {
  auth: OpenSecretAuthState;

  /**
   * The client ID for this project/tenant.
   * A UUID that identifies which project/tenant this instance belongs to.
   */
  clientId: string;

  /** Self-reported host application for reporting; never an authorization claim. */
  clientApp?: ClientApp;

  /**
   * Optional API key for OpenAI endpoints.
   * When set, this will be used instead of JWT for /v1/* endpoints.
   */
  apiKey?: string;

  /**
   * Sets the API key to use for OpenAI endpoints.
   * @param key - The API key (UUID format) or undefined to clear
   */
  setApiKey: (key: string | undefined) => void;

  /**
   * Authenticates a user with email and password.
   *
   * - Calls the login API endpoint with the configured clientId
   * - Stores access_token and refresh_token in localStorage
   * - Updates the auth state with user information
   * - Throws an error if authentication fails
   *
   * @param email - User's email address
   * @param password - User's password
   * @returns A promise that resolves when authentication is complete
   * @throws {Error} If login fails
   */
  signIn: (email: string, password: string) => Promise<void>;

  /**
   * Password step of the two-step sign-in, with this provider's client ID.
   * An account without passkeys is signed in and loaded into `auth`; an
   * account with passkeys gets a challenge for `finishPasskeyLogin`.
   */
  loginV2: (email: string, password: string) => Promise<api.LoginV2Response>;

  /**
   * Finishes the two-step sign-in with the authenticator's assertion and loads
   * the signed-in user into `auth`.
   */
  finishPasskeyLogin: (
    challenge: api.PasskeyLoginChallenge,
    credential: PasskeyAssertionCredentialJSON
  ) => Promise<LoginResponse>;

  /**
   * Creates a new user account
   * @param email - User's email address
   * @param password - User's chosen password
   * @param inviteCode - Invitation code for registration
   * @param name - Optional user's full name
   * @returns A promise that resolves when account creation is complete
   * @throws {Error} If signup fails
   *
   *
   * - Calls the registration API endpoint
   * - Stores access_token and refresh_token in localStorage
   * - Updates the auth state with new user information
   * - Throws an error if account creation fails
   */
  signUp: (email: string, password: string, inviteCode: string, name?: string) => Promise<void>;

  /**
   * Authenticates a guest user with user id and password
   * @param id - User's unique id
   * @param password - User's password
   * @returns A promise that resolves when authentication is complete
   * @throws {Error} If login fails
   *
   *
   * - Calls the login API endpoint
   * - Stores access_token and refresh_token in localStorage
   * - Updates the auth state with user information
   * - Throws an error if authentication fails
   */
  signInGuest: (id: string, password: string) => Promise<void>;

  /**
   * Creates a new long-lived guest account with no email recovery.
   * @param password - User's chosen password. It can be changed while authenticated, but it cannot be recovered via email unless an email address is later added to the account.
   * @param inviteCode - Invitation code for registration
   * @returns A promise that resolves to the login response containing the guest ID
   * @throws {Error} If signup fails
   *
   *
   * - Calls the registration API endpoint
   * - Stores access_token and refresh_token in localStorage
   * - Updates the auth state with new user information
   * - Throws an error if account creation fails
   */
  signUpGuest: (password: string, inviteCode: string) => Promise<LoginResponse>;

  /**
   * Logs out the current user
   * @returns A promise that resolves when logout is complete
   * @throws {Error} If logout fails
   *
   *
   * - Calls the logout API endpoint with the current refresh_token
   * - Removes access_token, refresh_token from localStorage
   * - Removes session-related items from sessionStorage
   * - Resets the auth state to show no user is authenticated
   */
  signOut: () => Promise<void>;

  verifyEmail: typeof api.verifyEmail;
  requestNewVerificationCode: typeof api.requestNewVerificationCode;
  requestNewVerificationEmail: typeof api.requestNewVerificationCode;
  refetchUser: () => Promise<void>;
  changePassword: typeof api.changePassword;
  refreshAccessToken: typeof api.refreshToken;
  requestPasswordReset: (email: string, hashedSecret: string) => Promise<void>;
  confirmPasswordReset: (
    email: string,
    alphanumericCode: string,
    plaintextSecret: string,
    newPassword: string
  ) => Promise<void>;
  /**
   * Reports which completions a pending password reset supports
   * @param email - The email address the reset was requested for
   * @param alphanumericCode - The code from the password reset email
   * @param plaintextSecret - The plaintext secret hashed in requestPasswordReset
   * @returns Which completions the account supports (recovery code, passkeys, destructive reset)
   * @throws {Error} With the same generic message for every invalid proof
   *
   * The reset request stays active, so this can be called before choosing
   * how to complete the reset.
   */
  getPasswordResetOptions: (
    email: string,
    alphanumericCode: string,
    plaintextSecret: string
  ) => Promise<api.PasswordResetOptions>;
  /**
   * Completes a password reset
   * @param email - The email address the reset was requested for
   * @param alphanumericCode - The code from the password reset email
   * @param plaintextSecret - The plaintext secret hashed in requestPasswordReset
   * @param newPassword - The new password
   * @param completion - Preserve data with the recovery code, discard enrolled passkeys with `recover_passkeys`, or acknowledge data loss
   * @param options - The `getPasswordResetOptions` result, so a passkey account's reset goes out in one request
   * @returns Whether the reset account is now signed in, or how the user signs in next
   * @throws {Error} With the same generic message for every rejection
   *
   * A well-formed but wrong recovery code consumes the reset request; the
   * user must request a new reset email before trying again. A destructive
   * reset, or preserving the data of an account without passkeys, signs the
   * user in. Preserving the data of a passkey account, or removing its
   * passkeys with `recover_passkeys`, signs the user out; they sign in again
   * with the new password. A different account signed in meanwhile stays
   * signed in.
   */
  completePasswordReset: (
    email: string,
    alphanumericCode: string,
    plaintextSecret: string,
    newPassword: string,
    completion: api.PasswordResetCompletion,
    options?: Pick<api.PasswordResetOptions, "passkeys_enrolled">
  ) => Promise<PasswordResetOutcome>;
  /**
   * Fetches whether the signed-in user has an enrolled recovery code
   */
  getRecoveryCodeStatus: () => Promise<api.RecoveryCodeStatus>;
  /**
   * Enrolls a recovery code for the signed-in email-and-password user
   * @param currentPassword - The user's current password; pass `undefined` together with `stepUpToken` for a passkey two-factor account
   * @param stepUpToken - Single-use token from `finishPasskeyStepUp(start.challenge_id, ...)`,
   * where `start` is `await startPasskeyStepUp("recovery_enroll", ...)`
   * @returns The recovery code; the server never returns it again
   * @throws {Error} With status 409 when a recovery code is already enrolled
   */
  enrollRecoveryCode: (
    currentPassword: string | undefined,
    stepUpToken?: string
  ) => Promise<api.RecoveryCodeResponse>;
  /**
   * Replaces the enrolled recovery code; the previous code stops working
   * @param currentPassword - The user's current password; pass `undefined` together with `stepUpToken` for a passkey two-factor account
   * @param stepUpToken - Single-use token from `finishPasskeyStepUp(start.challenge_id, ...)`,
   * where `start` is `await startPasskeyStepUp("recovery_rotate", ...)`
   * @returns The replacement code; the server never returns it again
   */
  rotateRecoveryCode: (
    currentPassword: string | undefined,
    stepUpToken?: string
  ) => Promise<api.RecoveryCodeResponse>;
  /**
   * Removes the enrolled recovery code, so later password resets are destructive
   * @param currentPassword - The user's current password; pass `undefined` together with `stepUpToken` for a passkey two-factor account
   * @param stepUpToken - Single-use token from `finishPasskeyStepUp(start.challenge_id, ...)`,
   * where `start` is `await startPasskeyStepUp("recovery_disable", ...)`
   */
  disableRecoveryCode: (currentPassword: string | undefined, stepUpToken?: string) => Promise<void>;
  /**
   * Initiates the account deletion process for logged-in users
   * @param hashedSecret - Client-side hashed secret for verification
   * @returns A promise resolving to void
   * @throws {Error} If request fails
   *
   * This function:
   * 1. Requires the user to be logged in (uses authenticatedApiCall)
   * 2. Sends a verification email to the user's email address
   * 3. The email contains a confirmation code that will be needed for confirmation
   * 4. The client must store the plaintext secret for confirmation
   */
  requestAccountDeletion: (hashedSecret: string) => Promise<void>;

  /**
   * Confirms and completes the account deletion process
   * @param confirmationCode - The confirmation code from the verification email
   * @param plaintextSecret - The plaintext secret that was hashed in the request step
   * @returns A promise resolving to void
   * @throws {Error} If confirmation fails
   *
   * This function:
   * 1. Requires the user to be logged in (uses authenticatedApiCall)
   * 2. Verifies both the confirmation code from email and the secret known only to the client
   * 3. Permanently deletes the user account and all associated data
   * 4. After successful deletion, the client should clear all local storage and tokens
   */
  confirmAccountDeletion: (confirmationCode: string, plaintextSecret: string) => Promise<void>;
  initiateGitHubAuth: (inviteCode: string, redirectUrl?: string) => Promise<api.GithubAuthResponse>;
  handleGitHubCallback: (code: string, state: string, inviteCode: string) => Promise<void>;
  initiateGoogleAuth: (inviteCode: string, redirectUrl?: string) => Promise<api.GoogleAuthResponse>;
  handleGoogleCallback: (code: string, state: string, inviteCode: string) => Promise<void>;
  initiateAppleAuth: (inviteCode: string, redirectUrl?: string) => Promise<api.AppleAuthResponse>;
  handleAppleCallback: (code: string, state: string, inviteCode: string) => Promise<void>;
  handleAppleNativeSignIn: (appleUser: api.AppleUser, inviteCode?: string) => Promise<void>;
  mintNativeHandoffGrant: typeof api.mintNativeHandoffGrant;
  /** Lists durable user and managed-host sessions for the signed-in user. */
  fetchSessions: () => Promise<api.SessionListResponse>;
  /** Revokes a single user or managed-host session by ID. */
  revokeSession: (sessionId: string) => Promise<api.RevokeSessionResponse>;
  /**
   * Revokes all other active user sessions (preserving the current session),
   * and optionally active managed-host sessions as well.
   */
  revokeOtherSessions: (
    request?: api.RevokeOtherSessionsRequest
  ) => Promise<api.RevokeOtherSessionsResponse>;

  /**
   * Custom fetch function for AI requests that handles encryption
   * and token refreshing.
   *
   * Meant to be used with the OpenAI JS library
   *
   * Example:
   * ```tsx
   * const openai = new OpenAI({
   *   baseURL: `${os.apiUrl}/v1/`,
   *   dangerouslyAllowBrowser: true,
   *   apiKey: "the-api-key-doesnt-matter",
   *   defaultHeaders: {
   *     "Accept-Encoding": "identity"
   *   },
   *   fetch: os.aiCustomFetch,
   *   // OpenSecret exposes an explicit replay contract; keep transport retries disabled.
   *   maxRetries: 0
   * });
   * ```
   */
  aiCustomFetch: (input: string | URL | Request, init?: RequestInit) => Promise<Response>;

  /**
   * Returns the current OpenSecret enclave API URL being used
   * @returns The current API URL
   */
  apiUrl: string;

  /**
   * PCR0 trust policy enforced before every non-loopback session key exchange.
   * The trust environment defaults to production.
   */
  pcrConfig: PcrConfig;

  /**
   * Gets an attested session after enforcing the effective PCR0 trust policy
   */
  getAttestation: (
    forceRefresh?: boolean,
    explicitApiUrl?: string,
    explicitPcrConfig?: PcrConfig
  ) => Promise<Attestation>;

  /**
   * Authenticates an attestation document
   */
  authenticate: typeof authenticate;

  /**
   * Parses an attestation document for viewing
   */
  parseAttestationForView: (
    document: AttestationDocument,
    cabundle: Uint8Array[],
    pcrConfig?: PcrConfig
  ) => Promise<ParsedAttestationView>;

  /**
   * AWS root certificate in DER format
   */
  awsRootCertDer: typeof AWS_ROOT_CERT_DER;

  /**
   * Expected hash of the AWS root certificate
   */
  expectedRootCertHash: typeof EXPECTED_ROOT_CERT_HASH;

  /**
   * Gets and verifies an attestation document from the enclave
   * @returns A promise resolving to the parsed attestation document
   * @throws {Error} If attestation fails or is invalid
   *
   *
   * This is a convenience function that:
   * 1. Fetches the attestation document with a random nonce
   * 2. Authenticates the document
   * 3. Parses it for viewing
   */
  getAttestationDocument: () => Promise<ParsedAttestationView>;

  /**
   * Generates a JWT token for use with third-party services
   * @param audience - Optional audience value for the target service
   * @returns A promise resolving to the token response
   * @throws {Error} If:
   * - The user is not authenticated
   * - The audience value is invalid (if provided)
   *
   *
   * - Generates a signed JWT token for use with third-party services
   * - If audience is provided, it can be a valid URL or another accepted audience string
   * - If audience is omitted, a token with no audience restriction will be generated
   * - Requires an active authentication session
   * - Token can be used to authenticate with the specified service
   */
  generateThirdPartyToken: (audience?: string) => Promise<ThirdPartyTokenResponse>;

  /**
   * Fetches available AI models from the OpenAI-compatible API
   * @returns A promise resolving to an array of Model objects
   * @throws {Error} If:
   * - The request fails
   *
   *
   * - Returns a list of available AI models from the configured OpenAI-compatible API
   * - Response is encrypted and automatically decrypted
   * - Before sign-in, uses an attested encrypted session without identity authorization
   * - When a JWT or API key is present, preserves authenticated model filtering
   */
  fetchModels: () => Promise<api.ModelListItem[]>;

  /**
   * Fetches OpenSecret's model catalog with display metadata and stable aliases.
   */
  fetchModelCatalog: () => Promise<api.ModelCatalogResponse>;

  /**
   * Uploads a document for text extraction and processing
   * @param file - The file to upload (File or Blob object)
   * @returns A promise resolving to the task ID and initial metadata
   * @throws {Error} If:
   * - The file exceeds 10MB size limit
   * - The user is not authenticated (or is a guest user)
   * - Usage limits are exceeded (403)
   * - Processing fails (500)
   *
   * @description
   * This function uploads a document to the Tinfoil processing service which:
   * 1. Accepts the document and returns a task ID immediately
   * 2. Processes the document asynchronously in the background
   * 3. Maintains end-to-end encryption using session keys
   *
   * Common supported formats include PDF, DOCX, XLSX, PPTX, TXT, RTF, and more.
   * Guest users will receive a 401 Unauthorized error.
   *
   * Example usage:
   * ```typescript
   * const file = new File(["content"], "document.pdf", { type: "application/pdf" });
   * const result = await context.uploadDocument(file);
   * console.log(result.task_id); // Task ID to check status
   * ```
   */
  uploadDocument: (file: File | Blob) => Promise<api.DocumentUploadInitResponse>;

  /**
   * Checks the status of a document processing task
   * @param taskId - The task ID returned from uploadDocument
   * @returns A promise resolving to the current status and optionally the processed document
   * @throws {Error} If:
   * - The user is not authenticated
   * - The task ID is not found (404)
   * - The user doesn't have access to the task (403)
   *
   * @description
   * This function checks the status of an async document processing task.
   * Status values include:
   * - "pending": Document is queued for processing
   * - "started": Document processing has begun
   * - "success": Processing completed successfully (document field will be populated)
   * - "failure": Processing failed (error field will contain details)
   *
   * Example usage:
   * ```typescript
   * const status = await context.checkDocumentStatus(taskId);
   * if (status.status === "success" && status.document) {
   *   console.log(status.document.text);
   * }
   * ```
   */
  checkDocumentStatus: (taskId: string) => Promise<api.DocumentStatusResponse>;

  /**
   * Uploads a document and polls for completion
   * @param file - The file to upload (File or Blob object)
   * @param options - Optional configuration for polling behavior
   * @returns A promise resolving to the processed document
   * @throws {Error} If:
   * - Upload fails (see uploadDocument errors)
   * - Processing fails (error from server)
   * - Processing times out (exceeds maxAttempts)
   *
   * @description
   * This is a convenience function that combines uploadDocument and checkDocumentStatus
   * to provide a simple interface that handles the async processing automatically.
   *
   * Options:
   * - pollInterval: Time between status checks in milliseconds (default: 2000)
   * - maxAttempts: Maximum number of status checks before timeout (default: 150 = 5 minutes)
   * - onProgress: Callback function called on each status update
   *
   * Example usage:
   * ```typescript
   * const file = new File(["content"], "document.pdf", { type: "application/pdf" });
   * const result = await context.uploadDocumentWithPolling(file, {
   *   onProgress: (status, progress) => {
   *     console.log(`Status: ${status}, Progress: ${progress || 0}%`);
   *   }
   * });
   * console.log(result.text);
   * ```
   */
  uploadDocumentWithPolling: (
    file: File | Blob,
    options?: {
      pollInterval?: number;
      maxAttempts?: number;
      onProgress?: (status: string, progress?: number) => void;
    }
  ) => Promise<DocumentResponse>;

  /**
   * Creates a new API key for the authenticated user
   * @param name - A descriptive name for the API key
   * @returns A promise resolving to the API key details with the key value (only shown once)
   * @throws {Error} If the user is not authenticated or the request fails
   *
   * IMPORTANT: The `key` field is only returned once during creation and cannot be retrieved again.
   * The SDK consumer should prompt users to save the key immediately.
   */
  createApiKey: typeof api.createApiKey;

  /**
   * Lists all API keys for the authenticated user
   * @returns A promise resolving to an object containing an array of API key metadata (without the actual keys)
   * @throws {Error} If the user is not authenticated or the request fails
   *
   * Returns metadata about all API keys associated with the user's account.
   * Note that the actual key values are never returned - they are only shown once during creation.
   * The keys are sorted by created_at in descending order (newest first).
   */
  listApiKeys: typeof api.listApiKeys;

  /**
   * Deletes an API key by its name
   * @param name - The name of the API key to delete
   * @returns A promise that resolves when the key is deleted
   * @throws {Error} If the user is not authenticated or the API key is not found
   *
   * Permanently deletes an API key. This action cannot be undone.
   * Any requests using the deleted key will immediately fail with 401 Unauthorized.
   * Names are unique per user, so this uniquely identifies the key to delete.
   */
  deleteApiKey: typeof api.deleteApiKey;

  /**
   * Transcribes audio using the Whisper API
   * @param file - The audio file to transcribe (File or Blob object)
   * @param options - Optional transcription parameters
   * @returns A promise resolving to the transcription response
   * @throws {Error} If the user is not authenticated or transcription fails
   *
   * @description
   * This function transcribes audio using OpenAI's Whisper model via the encrypted API.
   *
   * Options:
   * - model: Model to use (default: "whisper-large-v3", routes to Tinfoil's whisper-large-v3-turbo)
   * - language: Optional ISO-639-1 language code (e.g., "en", "es", "fr")
   * - prompt: Optional context or previous segment transcript
   * - temperature: Sampling temperature between 0 and 1 (default: 0.0)
   *
   * Supported audio formats: MP3, WAV, MP4, M4A, FLAC, OGG, WEBM
   *
   * Example usage:
   * ```typescript
   * const audioFile = new File([audioData], "recording.mp3", { type: "audio/mpeg" });
   * const result = await context.transcribeAudio(audioFile, {
   *   language: "en",
   *   prompt: "This is a technical discussion about AI"
   * });
   * console.log(result.text);
   * ```
   */
  transcribeAudio: typeof api.transcribeAudio;

  /** Searches the public web through OpenSecret's configured search provider. */
  webSearch: typeof api.webSearch;

  /** Extracts sanitized Markdown from public URLs through OpenSecret's configured provider. */
  webExtract: typeof api.webExtract;

  /** Searches the public web through OpenSecret's Web Search V2 endpoint. */
  webSearchV2: typeof api.webSearchV2;

  /** Fetches sanitized text/Markdown from public URLs through OpenSecret's Web Contents V2 endpoint. */
  webContentsV2: typeof api.webContentsV2;

  /**
   * Answers typed System One questions (`noul`, `choice`, `score`) about a
   * state with calibrated probabilities. Uses the signed-in session, or an API
   * key through `options.apiKey`.
   */
  systemOne: typeof api.systemOne;

  /**
   * Lists user's responses with pagination
   * @param params - Optional parameters for pagination and filtering
   * @returns A promise resolving to a paginated list of responses
   * @throws {Error} If:
   * - The user is not authenticated
   * - The request fails
   * - Invalid pagination parameters
   *
   * @description
   * This function fetches a paginated list of the user's responses.
   * In list view, the usage and output fields are always null for performance reasons.
   *
   * Query Parameters:
   * - limit: Number of results per page (1-100, default: 20)
   * - after: UUID cursor for forward pagination
   * - before: UUID cursor for backward pagination
   * - order: Sort order (currently not implemented, reserved for future use)
   *
   * Pagination Examples:
   * ```typescript
   * // First page
   * const responses = await context.fetchResponsesList({ limit: 20 });
   *
   * // Next page
   * const nextPage = await context.fetchResponsesList({
   *   limit: 20,
   *   after: responses.last_id
   * });
   *
   * // Previous page
   * const prevPage = await context.fetchResponsesList({
   *   limit: 20,
   *   before: responses.first_id
   * });
   * ```
   */
  fetchResponsesList: (params?: api.ResponsesListParams) => Promise<api.ResponsesListResponse>;

  /**
   * Retrieves a single response by ID
   * @param responseId - The UUID of the response to retrieve
   * @returns A promise resolving to the response details
   */
  fetchResponse: (responseId: string) => Promise<api.ResponsesRetrieveResponse>;

  /**
   * Cancels an in-progress response
   * @param responseId - The UUID of the response to cancel
   * @returns A promise resolving to the cancelled response
   */
  cancelResponse: (responseId: string) => Promise<api.ResponsesCancelResponse>;

  /**
   * Deletes a response permanently
   * @param responseId - The UUID of the response to delete
   * @returns A promise resolving to deletion confirmation
   */
  deleteResponse: (responseId: string) => Promise<api.ResponsesDeleteResponse>;

  /**
   * Creates a new response with conversation support
   * @param request - The request parameters for creating a response
   * @returns A promise resolving to the created response or a stream
   */
  createResponse: typeof api.createResponse;

  /**
   * Creates a single conversation with optional metadata/project/pin state.
   */
  createConversation: typeof api.createConversation;

  /**
   * Retrieves a single conversation.
   */
  getConversation: typeof api.getConversation;

  /**
   * Updates a single conversation's metadata/project/pin state.
   */
  updateConversation: typeof api.updateConversation;

  /**
   * Deletes a single conversation.
   */
  deleteConversation: typeof api.deleteConversation;

  /**
   * Lists items in a single conversation.
   */
  listConversationItems: typeof api.listConversationItems;

  /**
   * Retrieves a single conversation item.
   */
  getConversationItem: typeof api.getConversationItem;

  /**
   * Lists all conversations with pagination (non-standard endpoint)
   * @param params - Optional pagination parameters
   * @returns A promise resolving to a paginated list of conversations
   * @description
   * This is a custom extension not part of the standard OpenAI API.
   * For standard conversation operations, use the OpenAI client directly:
   * - openai.conversations.create()
   * - openai.conversations.retrieve()
   * - openai.conversations.update()
   * - openai.conversations.delete()
   * - openai.conversations.items.list()
   * - openai.conversations.items.retrieve()
   */
  listConversations: typeof api.listConversations;

  /**
   * Deletes all conversations
   * @returns A promise resolving to deletion confirmation
   */
  deleteConversations: typeof api.deleteConversations;

  /**
   * Batch deletes multiple conversations by their IDs
   * @param ids - Array of conversation UUIDs to delete
   * @returns A promise resolving to per-item deletion results
   */
  batchDeleteConversations: typeof api.batchDeleteConversations;

  /**
   * Batch moves conversations into a project or clears project assignment.
   */
  batchUpdateConversationProject: typeof api.batchUpdateConversationProject;

  /**
   * Creates a new conversation project.
   */
  createConversationProject: typeof api.createConversationProject;

  /**
   * Lists conversation projects with pagination.
   */
  listConversationProjects: typeof api.listConversationProjects;

  /**
   * Retrieves a single conversation project.
   */
  getConversationProject: typeof api.getConversationProject;

  /**
   * Updates a conversation project and/or its project-scoped instructions.
   */
  updateConversationProject: typeof api.updateConversationProject;

  /**
   * Deletes a conversation project.
   */
  deleteConversationProject: typeof api.deleteConversationProject;

  /**
   * Creates a new instruction
   * @param request - The instruction creation parameters
   * @returns A promise resolving to the created instruction
   * @throws {Error} If the user is not authenticated or the request fails
   *
   * @description
   * Creates a new user instruction (system prompt).
   * If is_default is set to true, all other instructions are automatically set to is_default: false.
   * The prompt_tokens field is automatically calculated.
   */
  createInstruction: typeof api.createInstruction;

  /**
   * Lists user's instructions with pagination
   * @param params - Optional parameters for pagination and ordering
   * @returns A promise resolving to a paginated list of instructions
   * @throws {Error} If the user is not authenticated or the request fails
   *
   * @description
   * Fetches a paginated list of the user's instructions.
   * Results are ordered by updated_at by default (most recently updated first).
   */
  listInstructions: typeof api.listInstructions;

  /**
   * Retrieves a single instruction by ID
   * @param instructionId - The UUID of the instruction to retrieve
   * @returns A promise resolving to the instruction details
   * @throws {Error} If the instruction is not found or user doesn't have access
   */
  getInstruction: typeof api.getInstruction;

  /**
   * Updates an existing instruction
   * @param instructionId - The UUID of the instruction to update
   * @param request - The fields to update
   * @returns A promise resolving to the updated instruction
   * @throws {Error} If the instruction is not found or validation fails
   *
   * @description
   * At least one field must be provided.
   * If is_default: true is set, all other instructions are automatically set to is_default: false.
   * The prompt_tokens field is recalculated automatically if prompt changes.
   */
  updateInstruction: typeof api.updateInstruction;

  /**
   * Deletes an instruction permanently
   * @param instructionId - The UUID of the instruction to delete
   * @returns A promise resolving to deletion confirmation
   * @throws {Error} If the instruction is not found or user doesn't have access
   *
   * @description
   * Permanently deletes an instruction. This action cannot be undone.
   */
  deleteInstruction: typeof api.deleteInstruction;

  /**
   * Sets an instruction as the default
   * @param instructionId - The UUID of the instruction to set as default
   * @returns A promise resolving to the updated instruction
   * @throws {Error} If the instruction is not found
   *
   * @description
   * Sets the specified instruction as the default.
   * All other instructions for this user are automatically set to is_default: false.
   * This operation is idempotent.
   */
  setDefaultInstruction: typeof api.setDefaultInstruction;
};

export const OpenSecretContext = createContext<OpenSecretContextType>({
  auth: {
    loading: true,
    user: undefined
  },
  clientId: "",
  apiKey: undefined,
  setApiKey: () => {},
  signIn: async () => {},
  loginV2: async (): Promise<api.LoginV2Response> => {
    throw new Error("loginV2 requires an OpenSecretProvider");
  },
  finishPasskeyLogin: async (): Promise<LoginResponse> => {
    throw new Error("finishPasskeyLogin requires an OpenSecretProvider");
  },
  signUp: async () => {},
  signInGuest: async () => {},
  signUpGuest: async (): Promise<LoginResponse> => ({
    id: "",
    email: undefined,
    access_token: "",
    refresh_token: ""
  }),
  signOut: async () => {},
  verifyEmail: api.verifyEmail,
  requestNewVerificationCode: api.requestNewVerificationCode,
  requestNewVerificationEmail: api.requestNewVerificationCode,
  refetchUser: async () => {},
  changePassword: api.changePassword,
  refreshAccessToken: api.refreshToken,
  requestPasswordReset: async () => {},
  confirmPasswordReset: async () => {},
  getPasswordResetOptions: async () => ({
    recovery_enrolled: false,
    passkeys_enrolled: false,
    destructive_reset_available: false
  }),
  completePasswordReset: async () => ({ status: "sign_in_required" }),
  getRecoveryCodeStatus: async () => ({
    enrolled: false,
    issued_at: null,
    last_used_at: null,
    use_count: 0
  }),
  enrollRecoveryCode: async () => ({ recovery_code: "" }),
  rotateRecoveryCode: async () => ({ recovery_code: "" }),
  disableRecoveryCode: async () => {},
  requestAccountDeletion: async () => {},
  confirmAccountDeletion: async () => {},
  initiateGitHubAuth: async () => ({ auth_url: "", csrf_token: "" }),
  handleGitHubCallback: async () => {},
  initiateGoogleAuth: async () => ({ auth_url: "", csrf_token: "" }),
  handleGoogleCallback: async () => {},
  initiateAppleAuth: async () => ({ auth_url: "", state: "" }),
  handleAppleCallback: async () => {},
  handleAppleNativeSignIn: async () => {},
  mintNativeHandoffGrant: api.mintNativeHandoffGrant,
  fetchSessions: api.fetchSessions,
  revokeSession: api.revokeSession,
  revokeOtherSessions: api.revokeOtherSessions,
  aiCustomFetch: async () => new Response(),
  apiUrl: "",
  pcrConfig: DEFAULT_PCR_CONFIG,
  getAttestation: async () => ({
    sessionKey: null,
    sessionId: null
  }),
  authenticate,
  parseAttestationForView,
  awsRootCertDer: AWS_ROOT_CERT_DER,
  expectedRootCertHash: EXPECTED_ROOT_CERT_HASH,
  getAttestationDocument: async () => {
    throw new Error("getAttestationDocument called outside of OpenSecretProvider");
  },
  generateThirdPartyToken: async () => ({ token: "" }),
  fetchModels: api.fetchModels,
  fetchModelCatalog: api.fetchModelCatalog,
  uploadDocument: api.uploadDocument,
  checkDocumentStatus: api.checkDocumentStatus,
  uploadDocumentWithPolling: api.uploadDocumentWithPolling,
  createApiKey: api.createApiKey,
  listApiKeys: api.listApiKeys,
  deleteApiKey: api.deleteApiKey,
  transcribeAudio: api.transcribeAudio,
  webSearch: api.webSearch,
  webExtract: api.webExtract,
  webSearchV2: api.webSearchV2,
  webContentsV2: api.webContentsV2,
  systemOne: api.systemOne,
  fetchResponsesList: api.fetchResponsesList,
  fetchResponse: api.fetchResponse,
  cancelResponse: api.cancelResponse,
  deleteResponse: api.deleteResponse,
  createResponse: api.createResponse,
  createConversation: api.createConversation,
  getConversation: api.getConversation,
  updateConversation: api.updateConversation,
  deleteConversation: api.deleteConversation,
  listConversationItems: api.listConversationItems,
  getConversationItem: api.getConversationItem,
  listConversations: api.listConversations,
  deleteConversations: api.deleteConversations,
  batchDeleteConversations: api.batchDeleteConversations,
  batchUpdateConversationProject: api.batchUpdateConversationProject,
  createConversationProject: api.createConversationProject,
  listConversationProjects: api.listConversationProjects,
  getConversationProject: api.getConversationProject,
  updateConversationProject: api.updateConversationProject,
  deleteConversationProject: api.deleteConversationProject,
  createInstruction: api.createInstruction,
  listInstructions: api.listInstructions,
  getInstruction: api.getInstruction,
  updateInstruction: api.updateInstruction,
  deleteInstruction: api.deleteInstruction,
  setDefaultInstruction: api.setDefaultInstruction
});

/**
 * Provider component for OpenSecret authentication and API access.
 *
 * @param props - Configuration properties for the OpenSecret provider
 * @param props.children - React child components to be wrapped by the provider
 * @param props.apiUrl - URL of OpenSecret enclave backend
 * @param props.clientId - UUID identifying which project/tenant this instance belongs to
 * @param props.clientApp - Optional host application used only for usage reporting
 * @param props.clientPlatform - Optional host platform used only for release
 * verification counts; without it, or with `web`, the SDK reports a browser
 * bucket derived from `navigator.userAgent`
 * @param props.pcrConfig - Optional PCR0 trust policy enforced before session establishment; its environment defaults to production
 *
 * @remarks
 * This provider manages:
 * - User authentication state
 * - Authentication methods (sign in, sign up, sign out)
 * - Project/tenant identification via clientId
 *
 * @example
 * ```tsx
 * <OpenSecretProvider
 *   apiUrl='https://preview.opensecret.ai'
 *   clientId='550e8400-e29b-41d4-a716-446655440000'
 * >
 *   <App />
 * </OpenSecretProvider>
 * ```
 */
export function OpenSecretProvider({
  children,
  apiUrl,
  clientId,
  clientApp,
  clientPlatform,
  pcrConfig = DEFAULT_PCR_CONFIG
}: {
  children: React.ReactNode;
  apiUrl: string;
  clientId: string;
  clientApp?: ClientApp;
  clientPlatform?: ClientPlatform;
  pcrConfig?: PcrConfig;
}) {
  const [auth, setAuth] = useState<OpenSecretAuthState>({
    loading: true,
    user: undefined
  });
  const authenticatedUserId = auth.user?.user.id;
  const authLoadGeneration = useRef(0);
  const credentialChangeLoad = useRef<{ generation: number; done: Promise<void> } | undefined>(
    undefined
  );
  const authorityScope = snapshotTransportV2AuthorityScope(apiUrl, pcrConfig, "user");
  const authorityScopeKey = JSON.stringify([authorityScope.key, clientId]);
  const currentAuthorityScopeKey = useRef(authorityScopeKey);
  currentAuthorityScopeKey.current = authorityScopeKey;
  const [apiKey, setApiKeyState] = useState<string | undefined>();
  const [aiCustomFetch, setAiCustomFetch] = useState<OpenSecretContextType["aiCustomFetch"]>();

  // Validates UUID-with-dashes (v1–v5) and trims input; set undefined to clear
  const setApiKey = (key: string | undefined) => {
    if (key === undefined) {
      setApiKeyState(undefined);
      return;
    }
    const trimmed = key.trim();
    const uuidWithDashes =
      /^[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;
    if (!uuidWithDashes.test(trimmed)) {
      console.warn("setApiKey: provided key does not look like a UUID; clearing apiKey");
      setApiKeyState(undefined);
      return;
    }
    setApiKeyState(trimmed);
  };

  useEffect(() => {
    if (!apiUrl || apiUrl.trim() === "") {
      throw new Error(
        "OpenSecretProvider requires a non-empty apiUrl. Please provide a valid API endpoint URL."
      );
    }
    if (!clientId || clientId.trim() === "") {
      throw new Error(
        "OpenSecretProvider requires a non-empty clientId. Please provide a valid project UUID."
      );
    }
    api.setApiUrl(apiUrl, pcrConfig, clientApp, clientPlatform);

    // Configure the apiConfig service with the app URL
    // Using dynamic import to avoid circular dependencies
    import("./apiConfig").then(({ apiConfig }) => {
      const platformUrl = apiConfig.platformApiUrl || "";
      apiConfig.configure(apiUrl, platformUrl);
    });
  }, [apiUrl, clientId, pcrConfig, clientApp, clientPlatform]);

  // Create aiCustomFetch when API is configured (supports JWT or API key internally)
  useEffect(() => {
    if (apiUrl) {
      // Pass API key if available, otherwise falls back to JWT
      setAiCustomFetch(() =>
        createCustomFetch({
          apiKey,
          apiUrl,
          pcrConfig,
          clientApp,
          expectedUserId: authenticatedUserId
        })
      );
    } else {
      setAiCustomFetch(undefined);
    }
  }, [apiUrl, apiKey, authenticatedUserId, pcrConfig, clientApp]);

  async function fetchUser() {
    const generation = authLoadGeneration.current + 1;
    authLoadGeneration.current = generation;
    const capturedScope = authorityScope;
    const capturedScopeKey = authorityScopeKey;
    const ownsPublication = () =>
      authLoadGeneration.current === generation &&
      currentAuthorityScopeKey.current === capturedScopeKey;
    if (!readTransportV2Credentials(capturedScope.apiUrl, "user")) {
      if (!ownsPublication()) return;
      setAuth({
        loading: false,
        user: undefined
      });
      return;
    }

    const attempted = snapshotTransportV2Auth(capturedScope.apiUrl, "user");
    let authority: Awaited<ReturnType<typeof transportV2AuthRuntime.authority>> | undefined;
    try {
      authority =
        clientApp !== undefined
          ? await transportV2AuthRuntime.authority(
              capturedScope.apiUrl,
              capturedScope.pcrConfig,
              "user",
              clientApp
            )
          : await transportV2AuthRuntime.authority(
              capturedScope.apiUrl,
              capturedScope.pcrConfig,
              "user"
            );
      const user = await api.fetchUserWithTransportV2Authority(
        capturedScope.apiUrl,
        capturedScope.pcrConfig,
        authority
      );
      const decision = transportV2ProfilePublicationDecision(authority.snapshot, ownsPublication());
      if (decision === "reload") {
        void fetchUser();
        return;
      }
      if (decision === "discard") return;
      setAuth({
        loading: false,
        user
      });
    } catch (error) {
      if (!ownsPublication()) return;
      const sentWith = authority?.snapshot ?? attempted;
      const decision = transportV2ProfilePublicationDecision(sentWith, true);
      if (decision === "reload") {
        void fetchUser();
        return;
      }
      if (decision === "discard") return;
      console.error("Failed to fetch user:", error);
      setAuth({
        loading: false,
        user: undefined
      });
    }
  }

  useEffect(() => {
    setAuth({ loading: true, user: undefined });
    void fetchUser();
    // The signed-in account changed: a sign-in or sign-out here, a direct SDK
    // call, or a session the server revoked. The API key was scoped to the
    // previous account.
    const unsubscribe = subscribeTransportV2AuthInvalidation(authorityScope.apiUrl, "user", () => {
      authLoadGeneration.current += 1;
      setApiKeyState(undefined);
      if (readTransportV2Credentials(authorityScope.apiUrl, "user")) {
        setAuth({ loading: true, user: undefined });
        const done = fetchUser();
        credentialChangeLoad.current = { generation: authLoadGeneration.current, done };
      } else {
        setAuth({ loading: false, user: undefined });
      }
    });
    return () => {
      authLoadGeneration.current += 1;
      unsubscribe();
    };
  }, [authorityScopeKey]);

  /**
   * Loads the account a sign-in installed. When installing it changed the
   * signed-in account, the credential subscription already started that load;
   * wait for it rather than fetching the profile twice.
   */
  async function loadSignedInUser(generationBeforeSignIn: number): Promise<void> {
    const load = credentialChangeLoad.current;
    const startedDuringSignIn =
      load !== undefined &&
      load.generation > generationBeforeSignIn &&
      load.generation === authLoadGeneration.current;
    await (startedDuringSignIn ? load.done : fetchUser());
  }

  async function signIn(email: string, password: string) {
    console.log("Signing in");
    try {
      const generationBefore = authLoadGeneration.current;
      await api.fetchLogin(email, password, clientId);
      // Clear API key on new sign-in to ensure user-scoped keys
      setApiKey(undefined);
      await loadSignedInUser(generationBefore);
    } catch (error) {
      console.error(error);
      throw error;
    }
  }

  async function loginV2(email: string, password: string) {
    const generationBefore = authLoadGeneration.current;
    const response = await api.loginV2(email, password, clientId);
    if (response.status === "authenticated") {
      // Clear API key on new sign-in to ensure user-scoped keys
      setApiKey(undefined);
      await loadSignedInUser(generationBefore);
    }
    return response;
  }

  async function finishPasskeyLogin(
    challenge: api.PasskeyLoginChallenge,
    credential: PasskeyAssertionCredentialJSON
  ) {
    const generationBefore = authLoadGeneration.current;
    const response = await api.finishPasskeyLogin(challenge, credential);
    // Clear API key on new sign-in to ensure user-scoped keys
    setApiKey(undefined);
    await loadSignedInUser(generationBefore);
    return response;
  }

  // The SDK decides which credentials a reset may install or clear; this only
  // reports the outcome. Clearing the signed-in session reaches `auth`
  // through the invalidation subscription.
  async function completePasswordReset(
    email: string,
    alphanumericCode: string,
    plaintextSecret: string,
    newPassword: string,
    completion: api.PasswordResetCompletion,
    options?: Pick<api.PasswordResetOptions, "passkeys_enrolled">
  ): Promise<PasswordResetOutcome> {
    const generationBefore = authLoadGeneration.current;
    let reset: api.CompletePasswordResetResponse;
    try {
      reset = await api.completePasswordReset(
        email,
        alphanumericCode,
        plaintextSecret,
        newPassword,
        clientId,
        completion,
        options
      );
    } catch (error) {
      if (error instanceof PasswordResetSignInChangedError) {
        return { status: "sign_in_changed", userId: error.userId };
      }
      throw error;
    }
    if (reset.access_token) {
      // Clear API key on the new sign-in to ensure user-scoped keys
      setApiKey(undefined);
      await loadSignedInUser(generationBefore);
      return { status: "signed_in" };
    }
    return { status: reset.passkey_login_required ? "passkey_login_required" : "sign_in_required" };
  }

  async function signUp(email: string, password: string, inviteCode: string, name?: string) {
    try {
      const generationBefore = authLoadGeneration.current;
      await api.fetchSignUp(email, password, inviteCode, clientId, name || null);
      // Clear API key on new sign-up to ensure user-scoped keys
      setApiKey(undefined);
      await loadSignedInUser(generationBefore);
    } catch (error) {
      console.error(error);
      throw error;
    }
  }

  async function signInGuest(id: string, password: string) {
    console.log("Signing in Guest");
    try {
      const generationBefore = authLoadGeneration.current;
      await api.fetchGuestLogin(id, password, clientId);
      // Clear API key on guest sign-in to ensure user-scoped keys
      setApiKey(undefined);
      await loadSignedInUser(generationBefore);
    } catch (error) {
      console.error(error);
      throw error;
    }
  }

  async function signUpGuest(password: string, inviteCode: string) {
    try {
      const generationBefore = authLoadGeneration.current;
      const { access_token, refresh_token, id } = await api.fetchGuestSignUp(
        password,
        inviteCode,
        clientId
      );
      // Clear API key on guest sign-up to ensure user-scoped keys
      setApiKey(undefined);
      await loadSignedInUser(generationBefore);
      return { access_token, refresh_token, id };
    } catch (error) {
      console.error(error);
      throw error;
    }
  }

  async function signOut() {
    const refresh_token = clearUserCredentialsForSignOut(apiUrl, authenticatedUserId);
    setApiKey(undefined);
    setAuth({ loading: false, user: undefined });
    if (refresh_token) {
      try {
        await api.fetchLogout(refresh_token);
      } catch (error) {
        console.error("Error during logout:", error);
      }
    }
  }

  const initiateGitHubAuth = async (inviteCode: string, redirectUrl?: string) => {
    try {
      return await api.initiateGitHubAuth(clientId, inviteCode, redirectUrl);
    } catch (error) {
      console.error("Failed to initiate GitHub auth:", error);
      throw error;
    }
  };

  const handleGitHubCallback = async (code: string, state: string, inviteCode: string) => {
    try {
      const generationBefore = authLoadGeneration.current;
      await api.handleGitHubCallback(code, state, inviteCode);
      // Clear API key on OAuth sign-in to ensure user-scoped keys
      setApiKey(undefined);
      await loadSignedInUser(generationBefore);
    } catch (error) {
      console.error("GitHub callback error:", error);
      throw error;
    }
  };

  const initiateGoogleAuth = async (inviteCode: string, redirectUrl?: string) => {
    try {
      return await api.initiateGoogleAuth(clientId, inviteCode, redirectUrl);
    } catch (error) {
      console.error("Failed to initiate Google auth:", error);
      throw error;
    }
  };

  const handleGoogleCallback = async (code: string, state: string, inviteCode: string) => {
    try {
      const generationBefore = authLoadGeneration.current;
      await api.handleGoogleCallback(code, state, inviteCode);
      // Clear API key on OAuth sign-in to ensure user-scoped keys
      setApiKey(undefined);
      await loadSignedInUser(generationBefore);
    } catch (error) {
      console.error("Google callback error:", error);
      throw error;
    }
  };

  const initiateAppleAuth = async (inviteCode: string, redirectUrl?: string) => {
    try {
      return await api.initiateAppleAuth(clientId, inviteCode, redirectUrl);
    } catch (error) {
      console.error("Failed to initiate Apple auth:", error);
      throw error;
    }
  };

  const handleAppleCallback = async (code: string, state: string, inviteCode: string) => {
    try {
      const generationBefore = authLoadGeneration.current;
      await api.handleAppleCallback(code, state, inviteCode);
      // Clear API key on OAuth sign-in to ensure user-scoped keys
      setApiKey(undefined);
      await loadSignedInUser(generationBefore);
    } catch (error) {
      console.error("Apple callback error:", error);
      throw error;
    }
  };

  const handleAppleNativeSignIn = async (appleUser: api.AppleUser, inviteCode?: string) => {
    try {
      const generationBefore = authLoadGeneration.current;
      await api.handleAppleNativeSignIn(appleUser, clientId, inviteCode);
      // Clear API key on OAuth sign-in to ensure user-scoped keys
      setApiKey(undefined);
      await loadSignedInUser(generationBefore);
    } catch (error) {
      console.error("Apple native sign-in error:", error);
      throw error;
    }
  };

  const getAttestationDocument = async () => {
    const nonce = window.crypto.randomUUID();
    const response = await fetch(`${apiUrl}/attestation/${nonce}`);
    if (!response.ok) {
      throw new Error("Failed to fetch attestation document");
    }

    const data = await response.json();
    const verifiedDocument = await authenticate(
      data.attestation_document,
      AWS_ROOT_CERT_DER,
      nonce
    );
    return parseAttestationForView(verifiedDocument, verifiedDocument.cabundle, pcrConfig);
  };

  const value: OpenSecretContextType = {
    auth,
    clientId,
    clientApp,
    apiKey,
    setApiKey,
    signIn,
    loginV2,
    finishPasskeyLogin,
    signInGuest,
    signOut,
    signUp,
    signUpGuest,
    refetchUser: fetchUser,
    verifyEmail: api.verifyEmail,
    requestNewVerificationCode: api.requestNewVerificationCode,
    requestNewVerificationEmail: api.requestNewVerificationCode,
    changePassword: api.changePassword,
    refreshAccessToken: api.refreshToken,
    requestPasswordReset: (email: string, hashedSecret: string) =>
      api.requestPasswordReset(email, hashedSecret, clientId),
    confirmPasswordReset: (
      email: string,
      alphanumericCode: string,
      plaintextSecret: string,
      newPassword: string
    ) => api.confirmPasswordReset(email, alphanumericCode, plaintextSecret, newPassword, clientId),
    getPasswordResetOptions: (email, alphanumericCode, plaintextSecret) =>
      api.fetchPasswordResetOptions(email, alphanumericCode, plaintextSecret, clientId),
    completePasswordReset,
    getRecoveryCodeStatus: () => api.fetchRecoveryCodeStatus(authenticatedUserId),
    enrollRecoveryCode: (currentPassword, stepUpToken) =>
      api.enrollRecoveryCode(currentPassword, authenticatedUserId, stepUpToken),
    rotateRecoveryCode: (currentPassword, stepUpToken) =>
      api.rotateRecoveryCode(currentPassword, authenticatedUserId, stepUpToken),
    disableRecoveryCode: (currentPassword, stepUpToken) =>
      api.disableRecoveryCode(currentPassword, authenticatedUserId, stepUpToken),
    requestAccountDeletion: (hashedSecret) =>
      api.requestAccountDeletion(hashedSecret, authenticatedUserId),
    confirmAccountDeletion: (confirmationCode, plaintextSecret) =>
      api.confirmAccountDeletion(confirmationCode, plaintextSecret, authenticatedUserId),
    initiateGitHubAuth,
    handleGitHubCallback,
    initiateGoogleAuth,
    handleGoogleCallback,
    initiateAppleAuth,
    handleAppleCallback,
    handleAppleNativeSignIn,
    mintNativeHandoffGrant: api.mintNativeHandoffGrant,
    fetchSessions: () => api.fetchSessions(authenticatedUserId),
    revokeSession: (sessionId) => api.revokeSession(sessionId, authenticatedUserId),
    revokeOtherSessions: (request) => api.revokeOtherSessions(request, authenticatedUserId),
    aiCustomFetch: aiCustomFetch || (async () => new Response()),
    apiUrl,
    pcrConfig,
    getAttestation: (forceRefresh, explicitApiUrl, explicitPcrConfig) =>
      getTransportV2PublicAttestation(
        transportV2Runtime,
        apiUrl,
        pcrConfig,
        forceRefresh,
        explicitApiUrl,
        explicitPcrConfig
      ),
    authenticate,
    parseAttestationForView,
    awsRootCertDer: AWS_ROOT_CERT_DER,
    expectedRootCertHash: EXPECTED_ROOT_CERT_HASH,
    getAttestationDocument,
    generateThirdPartyToken: api.generateThirdPartyToken,
    fetchModels: () => api.fetchModels(apiKey),
    fetchModelCatalog: () => api.fetchModelCatalog(apiKey),
    uploadDocument: api.uploadDocument,
    checkDocumentStatus: api.checkDocumentStatus,
    uploadDocumentWithPolling: api.uploadDocumentWithPolling,
    createApiKey: api.createApiKey,
    listApiKeys: api.listApiKeys,
    deleteApiKey: (name) => api.deleteApiKey(name, authenticatedUserId),
    transcribeAudio: api.transcribeAudio,
    webSearch: api.webSearch,
    webExtract: api.webExtract,
    webSearchV2: api.webSearchV2,
    webContentsV2: api.webContentsV2,
    systemOne: api.systemOne,
    fetchResponsesList: api.fetchResponsesList,
    fetchResponse: api.fetchResponse,
    cancelResponse: (responseId) => api.cancelResponse(responseId, authenticatedUserId),
    deleteResponse: (responseId) => api.deleteResponse(responseId, authenticatedUserId),
    createResponse: api.createResponse,
    createConversation: api.createConversation,
    getConversation: api.getConversation,
    updateConversation: api.updateConversation,
    deleteConversation: (conversationId) =>
      api.deleteConversation(conversationId, authenticatedUserId),
    listConversationItems: api.listConversationItems,
    getConversationItem: api.getConversationItem,
    listConversations: api.listConversations,
    deleteConversations: () => api.deleteConversations(authenticatedUserId),
    batchDeleteConversations: (ids) => api.batchDeleteConversations(ids, authenticatedUserId),
    batchUpdateConversationProject: api.batchUpdateConversationProject,
    createConversationProject: api.createConversationProject,
    listConversationProjects: api.listConversationProjects,
    getConversationProject: api.getConversationProject,
    updateConversationProject: api.updateConversationProject,
    deleteConversationProject: (projectId) =>
      api.deleteConversationProject(projectId, authenticatedUserId),
    createInstruction: api.createInstruction,
    listInstructions: api.listInstructions,
    getInstruction: api.getInstruction,
    updateInstruction: api.updateInstruction,
    deleteInstruction: (instructionId) => api.deleteInstruction(instructionId, authenticatedUserId),
    setDefaultInstruction: api.setDefaultInstruction
  };

  return <OpenSecretContext.Provider value={value}>{children}</OpenSecretContext.Provider>;
}
