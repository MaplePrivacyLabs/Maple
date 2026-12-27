# Code Mode in a phone chat

Open **This iPhone** or **This phone** in Workspaces. A paired computer is
optional. The phone runs the Work agent and Python. Inference and web
requests still use your Maple account and a network connection.

## Try it

1. Tap **+** in the composer. Choose a few sample documents from Files or
   Android’s document picker. A cloud provider may need to download them.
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

Text-based PDFs, DOCX, XLSX, CSV, UTF-8 text, Markdown and JSON are
supported. For a cloud-native document, export a supported format from
its editor first. Work can create the same formats except PDF. The usual
PDF reader extracts text. Scanned pages may have no text. There is no OCR,
and layout, tables, headers and charts can lose detail. Work's spreadsheet
helper reads formulas as written and does not recalculate them. The Word
helper reads body paragraphs and writes simple documents.

Each chat holds at most 12 different files including drafts, up to 6 MiB
each and 12 MiB in total including cached PDF text. PDF text extraction is
limited to 100 pages. Keep a little space for results. If you hit a limit,
remove unneeded copies or start another chat with smaller files.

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

After a step finishes, you can switch chats, add another file or lock the
phone. When you come back, ask Maple to keep working in the same chat.
For example, if a workbook was ready in memory, ask “Save that workbook
now.” Work keeps recent idle interpreters in memory. An active step can
still be interrupted. Reopening the app never reruns code or sends a
message. Use **Continue** for an interrupted reply.

Work also saves a small, encrypted recovery record on this device. If the
app restarts or needs memory, the next Python cell in that chat can recover
simple values, rows and finished file buffers. Imports, functions, iterators
and live workbook objects need to be recreated. Large values may be omitted.
Ask Maple to save important results to **Files** as soon as they're ready.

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
| `maple.pdf(alias)`, `maple.text(alias)` | Page strings, or document text. On iPhone PDFKit can supply a bounded text layer. Otherwise Python can use pypdf. |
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

At cell boundaries the [guest codec](../crates/maple-work-python/python/variables.py)
copies eligible globals by value. It prioritizes buffers, then recent names.
It can store finite numbers, strings, booleans, None, lists, tuples, string-keyed
dictionaries, bytes, bytearrays and BytesIO buffers with their cursor positions.
A binding that exceeds a limit or contains an unsupported value is omitted as
a whole. Shared object identity is lost on recovery. The record is bounded
to 2 MiB. Capture and restore are metered, accept no host tool calls and
never replay source or deserialize executable objects.

The chat store seals the record separately using the account's existing chat
key. The encrypted manifest selects the current version for this installation,
account and chat generation. The store invalidates earlier writers on file
removal. A missing or unreadable record leaves the transcript and saved files
available. The host restores values only when Python next runs. It never
includes the recovery record in the model request.

## Verify a build

In the Work development shell run `just phone-python-test`. This builds
the same guest as the two platform recipes and runs both the interpreter
and application tests. Ordinary host tests can run without a WASI build.
A mobile target fails to build without the bundle.

[The builder](../scripts/prepare-phone-python.py) checks each source
against [the manifest](../scripts/phone-python.json), builds the command
and packages the library and notices. A checked adaptation of the pinned
openpyxl writer uses its in-memory worksheet stream in place of a temporary
file. Use `BytesIO` for the workbook and `in_memory=True` with XlsxWriter.
No host directory is mounted. The builder caches these artifacts under
`target/phone-python`. Use a supported build host with the pinned Python
3.14 shell. No guest code or package installation is needed at first launch.

For a device check, use synthetic documents. Verify that a file analysis
and a search with those documents attached finish without a review prompt.
Try a failing cell followed by a successful one. Expand the steps to
inspect the failure. Stop a running tool and reopen the chat. Confirm
that it waits for an explicit **Continue**. Export a draft, compare it
with the expected data and verify the original files are unchanged.
Repeat on another account to check that the chat is absent. Verify that
a remote task still honors its computer’s permission mode.
