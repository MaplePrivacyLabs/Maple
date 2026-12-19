# Transport V2 route and outcome diagnostics

Transport V2 carries every logical operation through one outer
`POST /v2/request`. That makes an outer edge failure ambiguous on its own: the
edge can observe a 5xx without knowing whether the record reached decryption,
which logical route ran, or whether the application returned a logical error
inside an outer `200`. The standard diagnostics provide bounded gateway-side evidence
when a request reaches the gateway. They cannot identify the inner route of a
particular edge 5xx without a trusted edge-to-enclave correlation key.

Source: `src/transport_v2/diagnostics.rs`, wired from
`src/transport_v2/gateway.rs`.

## Target and fields

Ordinary per-request and aggregate events use the dedicated target
`opensecret.transport_v2.diagnostics` and these stable field names:

| Field | Meaning |
| --- | --- |
| `kind` | `request` or `aggregate` |
| `stage` | `admission`, `envelope_decode`, `inner_dispatch`, `logical_response`, `encrypted_response`, `stream_terminal` |
| `route` | allowlisted route class, `unknown` before decryption, or `other` when no class matches |
| `method` | allowlisted HTTP method, or `other` |
| `outcome` | `admitted`, `rejected`, `decoded`, `dispatched`, `success`, `client_error`, `server_error`, `fallback`, `started`, `start_failed`, `ended`, `failed`, `disconnected` |
| `reason` | bounded failure reason, when one applies |
| `inner_status` | application HTTP status at `logical_response`; selected response-head status at later stages when known, including fallback 500 (not proof of delivery) |
| `outer_status` | outer transport status, present only when the gateway answers with an outer error: a rejection, or a response head that could not be sealed (`start_failed`, 503) |
| `window`, `total`, `suppressed` | aggregate counts (aggregate events only) |

`inner_status` and `outer_status` are deliberately separate fields. A logical
502 is `stage=logical_response outcome=server_error inner_status=502` inside an
outer `200`. The `/v2/request` gateway's outer rejections currently use HTTP
400, 413, 415, or 503; it does not generate an outer 502. An edge-generated
502 appears in edge telemetry, and may have no gateway diagnostic event.
Neither a logical 502 nor a gateway rejection establishes the cause of an edge
502.

If an application response head cannot be encoded, `logical_response` retains
the application's original status. An `encrypted_response` event records
`outcome=fallback`, `reason=invalid_response_head`, and `inner_status=500` for
the selected encrypted response. Later `started` and stream-terminal events
carry that selected 500 status when those stages are reached.

## Stages

| Stage | Emitted when |
| --- | --- |
| `admission` | a record is admitted, or rejected before decryption (content type, forbidden headers, query, oversize, session lookup, session store) |
| `envelope_decode` | the record fails incoming authentication, or the decrypted envelope is invalid, or a decrypted envelope classifies to a route |
| `inner_dispatch` | the logical request is handed to the application router, or it was handed over and never returned: `disconnected` (`request_future_dropped`) when the outer connection closed while the handler was still running, `failed` (`handler_panicked`) when the handler panicked |
| `logical_response` | the application returns, before response-head validation and encryption |
| `encrypted_response` | an invalid response head falls back to encrypted 500, the encrypted response head is sealed, or sealing it fails |
| `stream_terminal` | the encrypted body ends, fails, or is dropped before terminal |

Before the envelope decrypts there is no trustworthy `method` or `route`, so
those events carry `method=other route=unknown`. They never acquire an
inner-route label.

`disconnected` means the gateway stopped being read or waited on. At
`inner_dispatch` the outer connection closed before the application returned;
at `stream_terminal` the encrypted body was dropped before its terminal record.
Either can come from an edge or proxy timeout, a shutdown, or the client going
away. It does not identify which hop closed the connection. This is the gateway
event to look for when the edge reports a timeout or 5xx for a request that was
still running.

`logical_response` classes only 4xx as `client_error` and 5xx as
`server_error`; every other status is `success`.

## Route classes

Route classification matches only a fixed prefix table (`v1_chat_completions`,
`v1_responses`, `v1_conversations`, `v1_models`, `protected`, `platform`,
`oauth`, `auth`, `api_v1`, `health_check`, and the rest of
[`ROUTE_CLASSES`](../src/transport_v2/diagnostics.rs)). Dynamic path segments
and the whole query string are discarded, so a client cannot inject text into
`route`. Unmatched targets collapse to `other`, unknown methods to `other`.

## Volume control

The production default is `info,opensecret=debug`. The gateway controls
sampling and aggregation independently of the log filter. When the minute
maintenance pass removes expired sessions, it emits `purged expired transport-v2 sessions`
with the `removed` count at INFO. This counts sessions reclaimed by that pass only.

The defaults below are compiled in and apply when the variables are unset,
which is how the enclave runs: nothing needs to be set for diagnostics to be
on. Inside the enclave the only place to set them is `entrypoint.sh`, which is
part of the measured image, so changing a value there means a new EIF and PCR
approval. They change how many lines are written, never what a line contains.

| Variable | Default | Effect |
| --- | --- | --- |
| `TRANSPORT_V2_DIAGNOSTICS_SAMPLE_PERMILLE` | `10` | per-mille sampling of per-request success events; `0` makes them opt-in |
| `TRANSPORT_V2_DIAGNOSTICS_EXCEPTIONAL_BURST` | `20` | per-`(stage, route, outcome)` token bucket size for exceptional events |
| `TRANSPORT_V2_DIAGNOSTICS_EXCEPTIONAL_PER_MINUTE` | `60` | refill rate for that bucket |

Aggregate counts advance for every event and are emitted once per 60 seconds
from the gateway maintenance loop, one line per non-zero
`(stage, route, outcome)`. Cardinality is fixed by the enums, so nothing is
dropped; suppressed events are counted, not hidden. A per-key line is written
only when its outcome survives sampling or the token bucket. The exceptional
budget is per key; there is no separate global log-line cap across keys.

Sampling is per event, not per request. A sampled success line is one stage of
some request; its other stages are usually not written, and with no correlation
key the lines cannot be regrouped into a request. Use the aggregates for rates
and the per-request lines only as spot evidence that a stage and route occur.

The deployed filter is separate from this policy. Confirm the running
enclave's `RUST_LOG` includes the target at `info` (for example
`opensecret.transport_v2.diagnostics=info`); the default `opensecret=debug`
also matches it.

## Optional authenticated account events

Both the V2 and V3 handshakes use this gateway. Only the exact startup value
`TRANSPORT_V2_ACCOUNT_DIAGNOSTICS=1` enables account attribution. It is off
by default, including with DEBUG logging. A measured enclave needs an explicit
export in its entrypoint and a new image to enable it. The supplied entrypoint
leaves it unset. Remove the export and restart with the updated image to stop
collection. This does not remove any existing logs.

When enabled, [account.rs](../src/transport_v2/account.rs) emits one INFO event
on `opensecret.transport_v2.account` per authenticated user operation. The target
must pass the log filter. Events bypass the ordinary sampling and rate limits,
so plan for volume proportional to authenticated traffic. UUIDs never enter
ordinary stage events, aggregates, metric dimensions or transport session state.

- `kind="authenticated_operation"` carries `user_uuid` from the server's
  authenticated user record. A new dispatch starts empty even on a reused
  transport. A post-authentication denial still identifies the caller.
- `auth` identifies the credential or completed exchange. Access paths report
  `jwt`, `api_key` (the key owner's UUID) or `managed_host`. Sign-in and session
  paths report `password` (including registration), `oauth`, `native_handoff`,
  `managed_handoff`, `password_reset` (V2 completion that issues tokens),
  `refresh` or `managed_refresh` (including logout with that credential).
- `method` and `route` use the bounded classes above. This event further
  distinguishes `register`, `refresh`, `logout`, `password_reset`, `managed_refresh`,
  `managed_logout` and `api_keys`. No provider, key name or dynamic segment is used.
- `stage=logical_response` reports the application's `inner_status` and `outcome`
  when the handler returns. For a stream this describes the opening response.
  It cannot establish stream completion, delivery, inference execution or billing.
  If dispatch ends after authentication but before a response, `stage=inner_dispatch`
  reports `disconnected` or `failed` without a status.
- Optional `reason` distinguishes `usage_limit_reached`,
  `free_tier_token_limit_exceeded` and `email_verification_required` on 403,
  `rate_limit_exceeded` on 429 and `inference_capacity` on 429 or 503. Only
  matching status and error-code pairs produce these fixed labels. Other codes
  are omitted.

Handshakes, rejected credentials, lookup targets, OAuth initiation, anonymous
requests and separate platform identities have no account event. The account
UUID alone does not establish a person's identity, client address, or ownership
of any other operation.

## Edge correlation

There is no trusted correlation key spanning edge and enclave diagnostics.
`X-Session-Id`, `X-OpenSecret-Routing-Key` and the client-chosen request ID are
transport material or client-controlled. Do not log them or attempt to join
events with them. Compare rates by time window, stage and route class. Timing
alone cannot attribute an edge 502 or a network address to an account.

## Operator query

The `fmt` layer writes `field=value` text. In CloudWatch Logs Insights, filter
on the target and parse the fields you need in a narrow time window. This
query needs only `info`, never broad `DEBUG`:

```text
fields @timestamp, @message
| filter @message like /opensecret.transport_v2.diagnostics/
| filter @message like /kind=request/
| parse @message /stage=(?<stage>\S+) route=(?<route>\S+) method=(?<method>\S+) outcome=(?<outcome>\S+)/
| filter stage = "admission" or stage = "envelope_decode"
| stats count() as events by route, outcome
| sort events desc
```

To separate an outer failure from a logical one in the same window:

```text
fields @timestamp, @message
| filter @message like /opensecret.transport_v2.diagnostics/
| filter @message like /outcome=server_error/ or @message like /outer_status=5/
| parse @message /stage=(?<stage>\S+) route=(?<route>\S+) method=(?<method>\S+) outcome=(?<outcome>\S+)/
| stats count() as events by stage, route, outcome
```

For encrypted 500 fallbacks caused by response-head validation,
filter this target for `stage=encrypted_response outcome=fallback`; the preceding
`logical_response` event may show a different application status. Use aggregate
counts to include fallback events suppressed by the per-key token bucket.

Then inspect `stage=aggregate` lines for the outcomes that sampling or the
token bucket suppressed:

```text
fields @timestamp, @message
| filter @message like /kind=aggregate/
| filter @message like /suppressed=/
```

## Privacy and retention

The [security boundary](transport-v2-protocol.md#security-boundary) permits
account attribution only in the dedicated opt-in event. A persistent UUID
lets the host and log readers link activity across sessions and to account or
usage records. Treat the output as identifiable. The tracing filter controls
emission only. Both targets share the host logging path. Before enabling,
verify restricted access, retention and forwarding for the entire destination,
including any copies. Leave the option off if those controls are unsuitable.
The application adds no storage or expiration policy.

Never log client addresses, raw targets, path parameters, queries, headers,
credentials, session or transport request identifiers, email addresses,
bodies, prompts, responses or provider payloads in these events.

Delivery is best effort. The host forwarder can split or combine lines, and
reconnection or delivery failures can lose output. Use complete records for
account analysis and ordinary aggregates for overall rates. A missing record
cannot establish the absence of a request.
