# Code Mode in a phone chat

Open **This iPhone** or **This phone** in Workspaces. A paired computer is
optional. The phone runs the Work agent and Python. Inference and web
requests still use your Maple account and a network connection.

## Try it

1. Tap **+** in the composer. Use **Choose Files**, **Photo Library** or
   **Paste image**. A cloud provider may need to download your selection.
   Work takes a copy of each selection. It does not watch a folder or
   update the original.
2. Ask a question about the copies. For example, “Compare the monthly
   payments in my workbook with the PDF statements using the rule in the
   Word brief. Which months need review?” Python can inspect the documents
   and compute totals before the model sees any rows.
3. Expand the steps to see what ran, including any failed attempts and
   retries. Work returns results to the model automatically. Results can
   include file contents. You can stop the turn while it runs.
4. Ask for a follow-up. Try “Change the threshold to $20. Make an Excel
   workbook with a breakdown by team and a short Word memo.” Tap a file
   link in the reply to review it. A linked filename on its own line
   gets a larger tap target. If the reply has no file links,
   drafts appear as cards below the answer. Other versions stay in
   **Files**. Check the figures and sources before use.
   Tap the chat title → **Files** to see **Created by Maple** and
   **Added by you**, reopen a file or remove a copy. Only new selections
   appear in the composer.
5. On iPhone use **Share** and choose **Save to Files**. On Android choose
   **Save a copy** or **Share**. The recipient app or storage provider then
   controls that copy. Only you can initiate the export.

Work reads photos, PDFs (including scans), DOCX, XLSX, CSV, UTF-8 text,
Markdown and JSON. Export cloud-native documents from their editor first.
Work can create drafts in these formats except photos and PDFs. Its
spreadsheet helper reads formulas as written without recalculating them.
The Word helper reads body paragraphs and writes simple documents.

Each chat holds at most 12 different files including drafts, up to 6 MiB
each and 12 MiB in total including older copies’ saved PDF text. PDF reads
are limited to 100 pages. Keep a little space for results. If you hit a
limit, remove unneeded copies or start another chat with smaller files.

## Photos and scans

For a receipt photo, ask “Which items have discounts?” Work takes a still
image, applies orientation, flattens transparency on white and creates a
JPEG with a long edge of at most 2,048 pixels. This removes embedded camera
metadata. Visible details in the image remain. The source can be up to
30 MiB. The file limits above apply to the new JPEG.

For a scanned statement, try “List the refunds by date, keep repeated
entries and check the balance.” Work looks at the page even when there is
selectable text. A heading can sit above a scanned table. Python chooses
one text representation per page so the same numbers don't appear twice.
The agent can compare both versions and inspect candidate rows. Check
signs, column alignment, handwriting and totals against the original.
A blank or unreadable page keeps its place in the result. Headers, charts
and small print can lose detail. Android's bundled reader targets Latin
script.

## What stays where

- Before the first message, selections live in memory. A warm return from
  the picker can restore them to the same account and draft. Send the
  first message before leaving that conversation or quitting the app.
- Work encrypts saved copies and generated drafts alongside the local
  chat. The record is bound to the account, installation, chat and chat
  generation. A file has a stable alias such as `f0bd8c593.pdf`. The
  agent sees aliases and extensions in its prompt. Picker names, provider
  URLs, grants and file paths are not included. Documents can of course
  contain identifying information themselves.
- New photos go to the selected Maple model if it accepts images.
  Otherwise Work asks the same Maple vision helper as desktop to describe
  them with your question. Later messages can request another look through
  Python. The chat stores the photo in **Files**, without a second image
  in the message log. An answer or printed result can include details
  from a photo after the original copy is removed.
- PDF text extraction and OCR run on the phone. Reading a PDF does not
  automatically send page images to a model. The model can still see
  excerpts or other data the Python step returns. See the
  [Android OCR notes](android-controller.md#android-ocr) for information
  about ML Kit and diagnostics.
- Work returns an opaque link for each saved draft in creation order.
  A Markdown destination such as `file:///maple/<document UUID>` resolves
  only inside this chat. It never goes to the OS as a file URL. Removing
  a copy retires its link, even if a new file uses the same name.
- Work sends messages, code and cell results to the model without a
  confirmation step. Printed text, the last expression and errors can
  include file contents. Each cell can return up to 16 KiB of output.
  The app keeps the tool results in the encrypted chat.
- Web searches and page requests go through Maple to Exa automatically,
  even in chats with files. The agent is instructed to keep private data
  out of queries, options and URLs. This is guidance to the model. The
  sandbox cannot guarantee that a web request contains no private data.
  Treat document and web content as untrusted. Only select files you are
  comfortable using with these tools.
- **Remove from chat** clears Python variables and removes that copy.
  Earlier messages, tool outputs, other files and exports remain.
  Delete the chat to remove its saved copies from Work. Native previews
  and sharing may use temporary unencrypted copies in private app storage.

## Pick up where you left off

When Maple finishes a Python step, you can lock the phone, switch chats
or close the app. Return to the same chat and ask Maple to keep working.
For example, ask it to change a value in an open workbook and save it.
The next Python call can pick up the workbook, its sheets, any functions,
and even a partly consumed iterator.

Work keeps recent sessions in memory and saves an encrypted copy on this
phone after each successful cell. A failed or interrupted cell doesn't
replace that copy. Reopening the app never reruns code or sends a message.
Use **Continue** for an interrupted reply. If a cell had already contacted
a web service, stopping it can't undo that request.

Recovery is temporary. After three days without a successful cell, Work
starts Python fresh. It can also start fresh sooner if the runtime changes,
a cache write fails or the phone reaches the cache limit. Save important
results to **Files**. Chat history and saved files survive cache eviction.

Removing a file clears the live interpreter and the recovery record for
that chat. Deleting the chat deletes both along with the chat's files.
Signing out drops the live interpreters. Saved data remains tied to the
same account on this installation. There is no background Python service,
folder access or cross-device sync.

## Implementation

The [phone host](../crates/maple-work-mobile/src/application/phone/engine.rs)
uses the normal [Work session](../crates/maple-work-session/src). Pi
still owns the model loop, streaming, tool validation and history.
The only tool in a phone model request is `python(code)`. Remote tasks
continue to use the tools and permissions on their computer.

[The mobile runtime](../crates/maple-work-python) interprets a fixed
CPython 3.14 WASI build with Wasmi. It starts lazily. A chat owns an
interpreter, with no user file system, process, package installer or
network capability. A minimal WASI adapter serves a read-only standard
library and a bounded request channel. Desktop's [native Python
worker](../crates/maple-code-mode) still uses its separate process and
lifecycle. Neither mobile platform runs the desktop daemon.

The bundled `maple` module can call these operations.

| Python | Result |
| --- | --- |
| `maple.files()` | Aliases of the chat's copies and drafts |
| `maple.read(alias)` | Bytes of one copy |
| `maple.link(alias)` | The Markdown destination of a copy or draft |
| `maple.describe_image(alias, question)` | Ask Maple vision a focused question about one of this chat's imported JPEGs |
| `maple.pdf(alias)`, `maple.text(alias)` | Ordered page strings with empty slots, or document text with page labels and scan warnings |
| `maple.pdf_page(alias, page)` | One-based page, page count, preferred text, source, status, native text, OCR text and tables |
| `maple.pdf_tables(alias, page=None)` | Candidate tables with a one-based page number, source and rows of strings, preserving duplicate rows |
| `maple.table(alias, sheet=None)` | Rows including the header from CSV or XLSX |
| `maple.save(name, data)`, `maple.workbook(name, sheets)`, `maple.report(name, title, paragraphs)` | New files, staged until the cell succeeds |
| `maple.tools()`, `maple.call(tool, **arguments)` | Schemas and calls for the registered Work tools |
| `maple.web_search(query, num_results=5)` | Exa links and highlights as JSON text. See `maple.tools()` for options. |
| `maple.open_urls(urls, purpose)` | Extracted text for a batch of one to ten public HTTPS pages |

Rust validates each operation while the cell is suspended. Python can
call only Work’s `web_search` and `open_urls` V2 tools through Pi. For
older cells, `limit=` maps to `num_results=` and `maple.open_url(url, purpose)`
opens a batch of one. Both use Exa. Phone chats never use the legacy
provider or the desktop Auto classifier. Each request still requires a
live turn and account. Python has no network transport of its own.

The [phone reader](../crates/maple-work-mobile/src/scans.rs) works on
chat copies, on demand. It requests at most four pages at a time, checks
for cancellation and bounds the open chat’s in-memory page cache to 4 MiB.
A page request can target one page in a large document. PDFKit and Android
15+ can supply embedded text. On older Android or if a native reader is
unavailable, Python tries pypdf. iOS 26+ can return structured Vision tables.
Older iOS versions, the Vision fallback and Android use line positions to
suggest rows. Page status distinguishes `ok`, `incomplete` and `unreadable`.
Even `ok` means processing finished, without a guarantee of accuracy.

Photos are added only at the [current turn's context
boundary](../crates/maple-work-mobile/src/application/phone/engine/photos.rs).
Text-only models reuse the same description for subsequent steps in the
turn. Explicit image questions have a separate six-call limit per reply.

The guest has an 80 MiB linear memory limit. Each cell has an instruction
budget, up to 18 seconds of active runtime, 64 host requests and 24 MiB
of transfers. Host waits don't consume execution time. Each reply allows
up to 64 cells, including failed attempts, and eight web calls. With eight
cells left the host starts reminding the model to finish and save. A new
user message provides a fresh allowance.

### Python state

The [idle cache](../crates/maple-work-mobile/src/application/phone/scratchpads.rs)
keeps up to two interpreters with at most 96 MiB of combined guest linear
memory. The app evicts the least recently used interpreter first and drops
idle interpreters on memory pressure. The cache holds no host tools or account
sessions. Every cell still needs a live, authorized turn.

The [WASI reactor](../crates/maple-work-python/python/reactor.c) returns to
Rust after each cell. The host can pause an active cell for a tool reply
but never snapshots a suspended call. The build checks that the C stack
pointer is the only mutable global and that the function table is fixed.
The host verifies that the stack has unwound and the request channel is
empty before accepting a result.

The [snapshot](../crates/maple-work-python/src/snapshot.rs) contains the
guest's full linear memory, read positions in the bundled library and the
guest's elapsed monotonic time. This preserves shared references and Python
objects without calling object serialization hooks. Memory can include
earlier file contents and discarded Python data. Treat it as private,
executable state. The host compresses it with Zstandard and
[seals it](../crates/maple-work-mobile/src/storage/chats/python.rs) with
the existing per-account chat key. The public header contains the runtime
fingerprint and save time. Authentication binds both to the installation,
account, chat generation and record ID in the encrypted manifest.

Only a new call to Python can restore an image. The host checks the
fingerprint, age, authenticated record and size limits, then decompresses
directly into a fresh Wasm instance. Restoration runs no guest code.
The next cell uses current host permissions, tools and fresh execution
limits. No credentials, network clients, host file descriptors or active
requests are part of the snapshot. The model never receives the snapshot.

Work removes expired, incompatible and orphaned records at startup, when
opening the phone library and after writes. The newest records across
accounts share a 256 MiB budget. The age check also runs on access. File
removal invalidates older writers. Older variable-only records are
discarded on upgrade. Work never reads a snapshot from a user document.

## Verify a build

In the Work development shell run `just phone-python-test`. This builds
the same guest as the two platform recipes and runs both the interpreter
and application tests. Ordinary host tests can run without a WASI build.
A mobile target fails to build without the bundle.

[The builder](../scripts/prepare-phone-python.py) checks each source
against [the manifest](../scripts/phone-python.json), builds the reactor
and packages the library and notices. A checked adaptation of the pinned
openpyxl writer uses its in-memory worksheet stream in place of a temporary
file. Use `BytesIO` for the workbook and `in_memory=True` with XlsxWriter.
No host directory is mounted. The builder caches these artifacts under
`target/phone-python`. Use a supported build host with the pinned Python
3.14 shell. No guest code or package installation is needed at first launch.

For a device check, use synthetic documents. Include a bitmap statement
with two equal refunds on different days and a selectable heading. Check
that the answer counts both refunds once, then ask about a specific page.
Try a receipt photo with both a vision and a text-only model. Remove it
and verify that the old alias no longer resolves.

Verify that a file analysis
and a search with those documents attached finish without a review prompt.
Try a failing cell followed by a successful one. Expand the steps to
inspect the failure. Stop a running tool and reopen the chat. Confirm
that it waits for an explicit **Continue**. Export a draft, compare it
with the expected data and verify the original files are unchanged.
Repeat on another account to check that the chat is absent. Verify that
a remote task still honors its computer’s permission mode.

To check recovery, make a workbook and keep a Python reference to one
of its cells. Leave it unsaved. Lock and unlock the phone, then ask Maple
to modify that cell through the reference. After the reply, terminate
the app. Reopen the same chat and ask Maple to save the existing workbook.
Check the exported values independently. Remove the file and confirm that
the next cell starts fresh and another chat remains unaffected.
