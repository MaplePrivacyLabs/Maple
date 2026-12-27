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
3. When **Review request** appears, read the proposed result. **Allow once**
   sends just that result to the model and adds it to the chat. **Deny**
   discards the new drafts from that cell and clears the Python variables.
   The optional **Allow more results for this reply** covers up to 8 KiB of
   additional result text. It can include actual file contents. The grant
   ends with this reply. Web requests in chats with files still need their
   own approval.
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
- The model sees your messages, generated code, tool status and approved
  results. The host treats Python output and exceptions as private once a
  cell has read a copy. Variables can outlive a cell, so this also applies
  to later results from that interpreter. A result is limited to 4 KiB
  after a read. The optional extra allowance counts UTF-8 bytes. It never
  authorizes a web request.
- Work checks each proposed web request before dispatch. With files in a
  chat, even the Auto classifier is skipped to keep proposed queries off
  the network until you approve them. A web search or fetch shares the
  approved query or address with the service. Treat downloaded pages and
  document contents as untrusted. This review is not a guarantee against
  all information leakage.
- **Remove from chat** clears Python variables and removes that copy.
  Earlier messages, approved outputs, other files and exports remain.
  Delete the chat to remove its saved copies from Work. Native previews
  and sharing may use temporary unencrypted copies in private app storage.
- Variables are temporary. Reopening a chat, switching chats, changing
  the file set, stopping code or leaving the app may reset the interpreter.
  Completed files remain available. There is no background Python service,
  folder access or cross-device document sync.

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
| `maple.save(name, data)`, `maple.workbook(name, sheets)`, `maple.report(name, title, paragraphs)` | New files, staged until the cell succeeds and any required review completes |
| `maple.tools()`, `maple.call(tool, **arguments)` | Schemas and calls for the registered Work tools |
| `maple.web_search(query, limit=5)`, `maple.open_url(url, purpose)` | Public evidence through the corresponding Work web tool |

A cell suspends while the host checks a request. Rust validates each
operation. Tool calls follow Pi’s nested tool path and the same Work
policy. Only the two web tools are registered for now. Adding an MCP
server would require an explicit host registration, permissions and
lifecycle management. Python has no transport of its own.

The guest has an 80 MiB linear memory limit. Each cell has an instruction
budget, up to 18 seconds of active runtime, 64 host requests and 24 MiB
of transfers. Host waits and reviews don't consume execution time. Each
reply allows up to 16 cells and eight web calls. These limits apply to
the interpreter and its tools, not to total app memory or model charges.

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

For a device check, use synthetic documents. Try denying a result, then
allow just one. Verify that a subsequent web call shows the exact request.
Stop a running cell. Leave the app with a decision pending and check that
returning never grants it. Reopen the chat and inspect a draft. Export it,
compare it with the expected data, and verify the original files are
unchanged. Repeat on another account to check that the chat is absent.
