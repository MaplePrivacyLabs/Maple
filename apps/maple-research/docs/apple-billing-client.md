# Apple billing in the Maple application

The iOS app uses StoreKit for subscriptions and one-time credit purchases.
The regular application mounts `AppleBillingProvider`. A simulator-only
[StoreKit Lab](../frontend/src-tauri/tests/storekit/README.md) exercises the
same checkout, bridge and recovery code with an isolated local verifier.

## Ownership and recovery

Each authenticated OpenSecret credential revision owns a fresh
`AppleBillingSession`. The app installs the transaction listener before
enumerating purchases, then submits signed transactions to billing. Only the
transaction ID acknowledged by billing can be finished. The selected plan may
still come from a Team or another provider.

Logout and account deletion synchronously suspend this work before awaiting
other account cleanup. A failed logout can start a new session after cleanup;
confirmed deletion retains the old account's suspension. A local one-second
identity check reattaches recovery after SDK refresh without issuing network
requests itself. When the system sheet returns focus, the app defers any
automatic queue scan until checkout completes. The listener stays active.
If the native purchase call fails, the app checks for verified unfinished
purchases. The bridge can supply the last verified credit reply from memory
when the same account token and pack request recovery and the order is
missing from StoreKit's list. A normal scan never includes that extra reply.
With no returned transaction ID the app reports a balance refresh without
attributing a specific credit amount to that tap.

For a verified credit purchase, the app checks for an existing delivery after
a network interruption or HTTP 5xx. If it still needs confirmation it replays
the same signed receipt once after one second, with a five-second HTTP deadline.
A timeout or rate limit goes straight to the regular recovery schedule.
Transient failures retry at 15, 30, 60, 120, then 300 seconds. Foreground
and reconnect events respect that backoff. Unchanged
transactions rejected with HTTP 400/409 are not automatically resubmitted.
That in-memory suppression belongs to the Maple account and API origin and
survives an SDK credential refresh. New signed state for the transaction or
explicit Retry/Restore permits another attempt, including after support fixes
ownership. A rejected transaction never blocks independent transactions from
recovering. Every observed signed revision must be acknowledged before its ID
is finished; a successful listener completion reconciles all outstanding IDs
before clearing an earlier recovery error. Billing HTTP
has a 30-second deadline, including its response body. Apple purchase and
restore authentication sheets are not timed out by that HTTP deadline.

Neither signed transactions nor billing bearer tokens are persisted by the new
client code. The shared billing service also fences token minting, responses,
checkout redirects, and portal opening against the account and credential
revision that started the operation.

## Pricing and management

- Native iOS mounts an Apple pricing page instead of the legacy checkout
  component. Product IDs use `cloud.opensecret.maple` or the separate
  `cloud.opensecret.maple.dev` app according to the compiled app variant.
- Prices come exclusively from StoreKit. Subscription offers require the expected
  monthly period. Missing products and invalid variants cannot start a purchase.
  Storefront changes refresh the catalog.
- `ios_iap_enabled` controls new purchases only. Missing flags fail closed.
  Restore, confirmation retry, and Apple management remain available.
- Existing Team/provider subscriptions block a conflicting new Apple subscription.
  An Apple subscription also directs other platforms to Apple management rather
  than starting another provider's checkout.
- Billing settings list every server-reported subscription, including one not
  selected for quota. Apple uses the native sheet on iOS and Apple's fixed
  subscription-management URL elsewhere. Stripe cancellation management remains
  available independently.
- Ownership conflicts retain account-specific recovery guidance. Purchase
  confirmation names the purchased plan as current only when billing actually
  selects that plan; acknowledgement alone does not imply an entitlement change.
- Anonymous accounts may buy with Apple, but must preserve their Maple Account
  ID and password. Restoring a purchase does not recover a lost Maple login.
- The iOS application hides web checkout, Team seat-purchase prompts,
  subscription-pass entry, and web discount promotions. Existing usage, API
  keys, Team membership, and provider subscription management remain available.

The US external-checkout link is a separate rollout and is not offered by this
change, even if its server flag is enabled. Questions about App Review's
treatment of existing Team access, credit-funded usage, and issued passes remain
product/review decisions; hiding purchase controls does not settle those issues.

## One-time credit packs

Open **Settings → API & credits → Credits** on a paid plan. The usage screen
and limit prompt link here when billing offers packs. A purchase adds extra
usage after plan credits run out. Credits never expire and require an active
plan to spend. The selected plan, renewal date and payment provider stay intact.
Free accounts keep the upgrade path. Android remains balance-only and web
and desktop retain their separate checkout.

| Product suffix | Credits | US configuration target |
| --- | ---: | ---: |
| `.credits.20000` | 20,000 | $23 |
| `.credits.40000` | 40,000 | $46 |
| `.credits.100000` | 100,000 | $114.99 |
| `.credits.400000` | 400,000 | $459.99 |

Use the compiled bundle ID as the prefix. The US prices apply a 15% increase
to the regular rate, rounded to the nearest available Apple price. App Store
Connect offers $114.99 and $459.99 for the two larger packs, one cent below
each calculated amount. Other storefronts use Apple's localized prices.
The screen displays the quantity and localized StoreKit price together. It never
computes a price, offers a custom amount or presents a web payment method.
Only unique matches between the compiled list, billing's `ios_credit_packs` and
StoreKit consumables with valid price metadata are actionable. If an explicitly
selected product disappears, a different pack requires a fresh selection.

Price loading runs alongside the balance query. Customers can select a pack
while StoreKit checks unfinished purchases. A tap during enumeration or a
billing refresh waits for the existing checks before presenting a payment
sheet. An unresolved credit or unverified transaction discards that tap.
Network confirmation of a verified subscription can continue in the
background. Leaving the screen, a changed offer or a late credit approval
cancels a tap before the sheet opens. Once Apple opens the sheet, a paid
receipt still goes through confirmation even if the customer navigates away.

The release app checks the verified app transaction environment. Production
offers are available to eligible accounts. Sandbox offers require
`ios_sandbox_credits_enabled` for a designated App Review account. An unknown
release environment fails closed. Maple Chat Dev uses the internal bundle and
the Dev server's Sandbox policy. The server verifies the actual transaction
independently. Neither a client flag nor a product listing grants credits.

Each purchase is quantity one and uses the account token. Credit receipts must
return the exact acknowledged ID and a matching `credit_purchase` with a
bounded integer credit amount. Refunds can reduce that amount to zero.
The client refreshes the owner's balance and usage, without adding the pack a
second time on retries. A delayed confirmation keeps Buy disabled and shows
the customer that no further purchase is needed.

The native bridge retains verified credit transactions in memory for an
explicit [StoreKit finish](https://developer.apple.com/documentation/storekit/transaction/finish()).
The transaction may be missing from a later StoreKit query. A missing ID
alone cannot establish delivery or completion. Billing must acknowledge the
exact order and every observed revision before finish. After finish returns,
the bridge drops the handle and remembers up to 32 recent credit IDs so a
lost response can be retried safely. A new verified revision takes priority.
An unverified update removes the handle, cached reply and completion marker.
The client retries a failed credit finish once immediately if no new revision
arrived, then retains its acknowledgement for scheduled recovery.

**Retry confirmation** rechecks unfinished purchases
without starting a new charge. Finished consumables are absent from current
entitlements. Signing back into the same Maple account retrieves its durable
balance.

### Independent delivery check

An Apple notification can deliver the order before the device can confirm it.
For a verified, unrevoked consumable, the app can check the exact delivery
through authenticated `POST /v1/maple/subscription/apple/credit-delivery`.
It sends only the StoreKit environment, string transaction ID and product ID.
After HTTP 400 from the receipt submission, it checks immediately and once
more after 1.8 seconds, allowing the notification time to arrive. Further
checks follow the regular backoff while the rejected receipt stays suppressed.
An unreadable success body or a malformed plan snapshot after a matching
grant also requires independent delivery evidence. A contradictory pack
or quantity fails validation. Rejections specific to a verified subscription
(HTTP 400 or 409) stay in subscription recovery without blocking credits.
Each check has a three-second deadline. An ownership conflict, authentication
failure or mismatched transaction ID never starts this fallback.

Only a matching, committed delivery for the current account permits finish.
An empty result or a balance increase alone proves nothing. The lookup also
checks the environment and validates the pack and net quantity. It refreshes
the balance without replacing the customer's selected plan. Roll out the
billing route first. An older server's 404 leaves the receipt pending and
does not prevent the normal transient-error replay.

## Validation boundaries

The billing, provider, catalog, and rendered-view tests exercise account
replacement, refresh, failed cleanup, retry, deadline, pending purchase,
conflict, and kill-switch behavior with synthetic inputs. They do not prove an
App Store purchase or Apple's server verification.

For normal-app simulator validation, leave `VITE_STOREKIT_EXPERIMENT` unset and
use the ordinary iOS build path. A combined Maple Dev build also needs the
separate Dev app configuration. Record the exact source revisions, native app
identity, compiled endpoints, and scenarios exercised.

Xcode-local StoreKit transactions must never be accepted by hosted billing.
For end-to-end Sandbox validation use a development-signed Maple Chat Dev build
on a device, with the local StoreKit configuration disabled and the matching
Dev billing catalog enabled. Verify a repeat purchase, delayed delivery,
cross-account recovery, balance after relaunch and an Apple refund notification.
The local verifier and simulator do not exercise Apple's servers.

## Account deletion

With billing configured, [OpenSecret](../../../services/opensecret/src/main.rs)
calls `prepare_account_deletion` synchronously before `mark_and_delete_user`.
If billing fails, deletion stops and the confirmation remains available for
a deliberate retry. If billing retires ownership and the later database
operation fails, the account can remain after billing access has changed.
Check both outcomes independently. Client session suspension provides no
cross-service rollback.
