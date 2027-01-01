// Export types from api
export type {
  LoginResponse,
  UserResponse,
  PasswordResetOptions,
  PasswordResetCompletion,
  CompletePasswordResetResponse,
  RecoveryCodeStatus,
  RecoveryCodeResponse,
  GithubAuthResponse,
  GoogleAuthResponse,
  NativeHandoffGrantResponse,
  DocumentResponse,
  DocumentUploadInitResponse,
  DocumentStatusRequest,
  DocumentStatusResponse,
  ApiKey,
  ApiKeyCreateResponse,
  ApiKeyListResponse,
  ListApiKeysOptions,
  ResponsesRetrieveResponse,
  ResponsesListResponse,
  ResponsesListParams,
  ResponsesCancelResponse,
  ResponsesDeleteResponse,
  ResponsesCreateRequest,
  ModelAliasId,
  ModelId,
  ModelAccessTier,
  ModelCapabilities,
  ReasoningEffort,
  ModelReasoning,
  ModelReasoningMetadata,
  ModelListItem,
  ModelVariantKind,
  ModelFastVariant,
  ModelCatalogItem,
  ModelGroup,
  ModelAlias,
  ModelCatalogResponse,
  Conversation,
  ConversationItem,
  ConversationCreateOptions,
  ConversationCreateRequest,
  ConversationUpdateOptions,
  ConversationUpdateRequest,
  ConversationItemsResponse,
  ConversationsListResponse,
  ConversationsListParams,
  ConversationDeleteResponse,
  ConversationsDeleteResponse,
  BatchDeleteConversationsRequest,
  BatchDeleteItemResult,
  BatchDeleteConversationsResponse,
  BatchUpdateConversationProjectRequest,
  BatchUpdateConversationProjectResponse,
  ConversationProject,
  ConversationProjectListItem,
  ConversationProjectsListResponse,
  ConversationProjectCreateRequest,
  ConversationProjectUpdateRequest,
  ConversationProjectListParams,
  ConversationProjectDeleteResponse,
  WebSearchWorkflow,
  WebSearchTimeRelative,
  WebSearchLens,
  WebSearchFilters,
  WebSearchRequest,
  WebSearchResult,
  WebSearchResponse,
  WebExtractRequest,
  WebExtractPageError,
  WebExtractPage,
  WebExtractResponse,
  WebSearchV2Type,
  WebSearchV2Category,
  WebSearchV2Request,
  WebSearchV2Result,
  WebSearchV2Response,
  WebContentsV2Request,
  WebContentSource,
  WebContentPage,
  WebContentsV2Response,
  AgentCreatedBy,
  MainAgentResponse,
  CreateSubagentRequest,
  AgentItemsListParams,
  ListSubagentsParams,
  SubagentResponse,
  SubagentListResponse,
  AgentDeletedObjectResponse,
  AgentMessageEvent,
  AgentDoneEvent,
  AgentErrorEvent,
  SessionCategory,
  RevocationReason,
  SessionSummary,
  SessionListResponse,
  RevokeSessionResponse,
  RevokeOtherSessionsRequest,
  RevokeOtherSessionsResponse
} from "./api";

// Export passkey sign-in, enrollment and management
export {
  loginV2,
  finishPasskeyLogin,
  startPasskeyRegistration,
  finishPasskeyRegistration,
  startPasskeyStepUp,
  finishPasskeyStepUp,
  listPasskeys,
  renamePasskey,
  deletePasskey,
  isPasskey2faRequiredError,
  PASSKEY_2FA_REQUIRED_CODE
} from "./api";
export type {
  LoginV2Response,
  PasskeyLoginChallenge,
  PasskeyRegistrationStart,
  PasskeyRegistrationStepUp,
  PasskeyRegistrationResult,
  PasskeyMetadata,
  PasskeyListResponse,
  PasskeyStepUpAction,
  PasskeyStepUpStart,
  PasskeyStepUpResult,
  PasskeyDeleteResult
} from "./api";
export {
  decodePasskeyCreationOptions,
  decodePasskeyRequestOptions,
  encodePasskeyRegistration,
  encodePasskeyAssertion,
  type PasskeyCreationOptionsJSON,
  type PasskeyRequestOptionsJSON,
  type PasskeyCredentialDescriptorJSON,
  type PasskeyRegistrationCredentialJSON,
  type PasskeyAssertionCredentialJSON
} from "./webauthn";
export { TransportV2PasskeyRestartRequired } from "./transportV2/runtime";

// Export API key management functions
export { createApiKey, listApiKeys, deleteApiKey } from "./api";

// Export session management functions
export { fetchSessions, revokeSession, revokeOtherSessions } from "./api";

export { mintNativeHandoffGrant } from "./api";

export {
  prepareNativeOAuthHandoff,
  readNativeUserAuth,
  installNativeOAuthHandoffCredentials,
  type NativeOAuthHandoffAuthFence,
  type NativeOAuthHandoffPreparation,
  type NativeUserCredentialPair,
  type NativeUserAuthState
} from "./transportV2/nativeAuth";

export { fetchModels, fetchModelCatalog } from "./api";

// Export conversation and conversation-project API functions
export {
  createConversation,
  getConversation,
  updateConversation,
  deleteConversation,
  listConversationItems,
  getConversationItem,
  listConversations,
  deleteConversations,
  batchDeleteConversations,
  batchUpdateConversationProject,
  createConversationProject,
  listConversationProjects,
  getConversationProject,
  updateConversationProject,
  deleteConversationProject
} from "./api";

// Export provider-neutral web API functions
export { webSearch, webExtract, webSearchV2, webContentsV2 } from "./api";

// Export System One (typed decisions)
export { systemOne, SystemOneError } from "./api";
export type {
  SystemOneRequest,
  SystemOneQuestion,
  SystemOneNoulQuestion,
  SystemOneChoiceQuestion,
  SystemOneScoreQuestion,
  SystemOneNoulCriteria,
  SystemOneOptions,
  SystemOneResponse,
  SystemOneAnswer,
  SystemOneNoulAnswer,
  SystemOneChoiceAnswer,
  SystemOneScoreAnswer,
  SystemOneUsage
} from "./api";

// Export Agent API functions
export {
  getMainAgent,
  deleteMainAgent,
  listMainAgentItems,
  getMainAgentItem,
  listSubagents,
  getSubagent,
  createSubagent,
  deleteSubagent,
  listSubagentItems,
  getSubagentItem
} from "./api";

// Export AI customization options
export type { ClientApp } from "./clientApp";
export type { ClientPlatform } from "./clientPlatform";

export {
  createCustomFetch,
  findOpenSecretInferenceCapacityError,
  OPEN_SECRET_INFERENCE_SEND_LIMIT_HEADER,
  OpenSecretInferenceCapacityError,
  REQUEST_NOT_DISPATCHED_CODE,
  type CustomFetchOptions,
  type RequestNotDispatchedMarker
} from "./ai";

// Export OpenAI-compatible Model type
export type { Model } from "./api";

// Export API configuration
export { apiConfig, type ApiContext, type ApiEndpoint } from "./apiConfig";

// Export the provider and context
export { OpenSecretProvider, OpenSecretContext } from "./main";
export { OpenSecretDeveloper, OpenSecretDeveloperContext } from "./developer";

// Export the hooks
export { useOpenSecret } from "./context";
export { useOpenSecretDeveloper } from "./developerContext";

// Export types needed by consumers
export type { OpenSecretAuthState, OpenSecretContextType, PasswordResetOutcome } from "./main";
export type {
  OpenSecretDeveloperAuthState,
  OpenSecretDeveloperContextType,
  DeveloperRole,
  OrganizationDetails,
  ProjectDetails,
  ProjectSettings,
  PushSettings
} from "./developer";
export type { AttestationDocument } from "./attestation";
export {
  AttestationClockSkewError,
  ATTESTATION_NOT_BEFORE_LEEWAY_MS,
  type AttestationClockSkewDetails
} from "./attestationClock";
export type { ParsedAttestationView } from "./attestationForView";
export type { PcrConfig, PcrEnvironment, Pcr0ValidationResult } from "./pcr";
export { Pcr0ValidationError } from "./pcr";
export { ReleaseVerificationError } from "./releaseEvidence/errors";

// Export crypto utilities
// TODO: these can actually just be used internally by the password reset function
export { generateSecureSecret, hashSecret } from "./crypto";

export {
  RECOVERY_CODE_PREFIX,
  RECOVERY_CODE_ALPHABET,
  RECOVERY_CODE_GROUP_SIZE,
  RECOVERY_CODE_VERSION,
  RECOVERY_CODE_SECRET_BYTES,
  RECOVERY_CODE_CHECKSUM_BYTES,
  RECOVERY_CODE_PAYLOAD_LENGTH,
  RECOVERY_CODE_NORMALIZED_LENGTH,
  RECOVERY_CODE_MAX_INPUT_LENGTH,
  RecoveryCodeFormatError,
  normalizeRecoveryCode,
  validateRecoveryCode,
  stripRecoveryCodeSeparators
} from "./recoveryCode";

export {
  getAuthenticatedUserId,
  ACCOUNT_CREDENTIAL_MISMATCH_CODE,
  PasswordResetSignInChangedError
} from "./credentialIdentity";
