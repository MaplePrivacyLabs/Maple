"""The phone scratchpad. The Rust host is the authority for every request."""
import io
import json


def files():
    """List file handles available to this chat. Handles have no directory."""
    return json.loads(_request("files"))


def link(name):
    """Get the chat-only Markdown destination for a copy or saved draft."""
    return _request("link", name).decode()


def read(name):
    """Get the selected copy as bytes, never a path or a provider credential."""
    return _request("read", name)


def save(name, data):
    """Stage a new copy. Only the user can export a draft from Work."""
    if isinstance(data, io.BytesIO):
        data = data.getvalue()
    if isinstance(data, str):
        data = data.encode()
    if not isinstance(data, (bytes, bytearray)):
        raise TypeError("save accepts text, bytes or BytesIO")
    _request("save", name, bytes(data))


def call(tool, **arguments):
    """Invoke a tool from tools() with its declared arguments."""
    return _request("call", tool, json.dumps(arguments, allow_nan=False).encode()).decode()


def tools():
    """Return this session's callable tool schemas."""
    return json.loads(_request("tools"))


def web_search(query, *, num_results=None, limit=None, **options):
    """Search via Maple. See tools() for the available Exa options."""
    # Older cells use limit. It maps to the same V2 request.
    if num_results is None:
        num_results = limit
    if num_results is not None:
        options["num_results"] = num_results
    return call("web_search", query=query, **options)


def open_urls(urls, purpose, **options):
    """Fetch text from one to ten public HTTPS pages in one request."""
    return call("open_urls", urls=urls, purpose=purpose, **options)


def open_url(url, purpose, **options):
    """Single-page convenience for existing cells. Uses the same batch tool."""
    return open_urls([url], purpose, **options)


def describe_image(name, question=""):
    """Ask Maple's vision model about a photo attached to this chat."""
    if not isinstance(question, str) or len(question.encode()) > 4096:
        raise ValueError("Use a short question about this image")
    return _request("describe_image", name, question.encode()).decode()


def _page_number(page):
    if type(page) is not int or not 1 <= page <= 100:
        raise ValueError("Select a PDF page from 1 to 100")
    return page


def _embedded(name, page):
    from pypdf import PdfReader
    doc = PdfReader(io.BytesIO(read(name)))
    count = len(doc.pages)
    if not 1 <= count <= 100 or (page is not None and page > count):
        raise ValueError("Select a PDF up to 100 pages and a page in that document")
    selected = [page] if page else range(1, count + 1)
    result = {}
    for number in selected:
        try:
            result[number] = doc.pages[number - 1].extract_text() or ""
        except Exception:
            result[number] = ""
    return count, result


def _best_page(item):
    native, scan = (item["native"] or "").strip(), item["ocr"].strip()
    # A selectable header, footer or watermark is not evidence that the rest
    # of the page is searchable. Prefer exact embedded digits when coverage
    # is comparable. Never append a second copy of the same page.
    def size(text):
        return sum(c.isalnum() for c in text)
    if native and (not scan or size(native) * 1.15 >= size(scan)):
        text, source = native, "native"
    elif scan:
        text, source = scan, "ocr"
    else:
        text, source = "", "none"
    status = "unreadable" if not text else "ok" if item["complete"] else "incomplete"
    return dict(page=item["page"], page_count=item["page_count"], text=text,
                source=source, status=status, native_text=native, ocr_text=scan,
                tables=item["tables"], table_source=item["table_source"])


def _pdf_pages(name, page=None):
    payload = b"" if page is None else str(_page_number(page)).encode()
    raw = _request("pages", name, payload)
    items = json.loads(raw) if raw else []
    # Older phone copies may only have a list of embedded text strings.
    if not items or isinstance(items[0], str):
        if items:
            count = len(items)
            texts = dict(enumerate(items, 1))
        else:
            count, texts = _embedded(name, page)
        if page and page not in texts:
            raise ValueError("Page is outside the PDF")
        items = [dict(page=n, page_count=count, native=texts[n], complete=False,
                      ocr="", tables=[], table_source="none") for n in ([page] if page else texts)]
    elif any(item["native"] is None for item in items):
        # Android 9–14 has a renderer but no PDF text API. Keep the embedded
        # layer if pypdf can read it and agrees with the OS on page numbering.
        try:
            count, texts = _embedded(name, page)
            if count == items[0]["page_count"]:
                for item in items:
                    if item["native"] is None:
                        item["native"] = texts.get(item["page"], "")
        except Exception:
            pass
    return [_best_page(item) for item in items]


def _warn_about_gaps(pages):
    uncertain = [p["page"] for p in pages if p["status"] != "ok"]
    if uncertain:
        import sys
        print(f"Scan incomplete on pages {uncertain}. Check maple.pdf_page for details.", file=sys.stderr)


def pdf(name):
    """List best page texts in order. An unreadable page keeps its empty slot."""
    pages = _pdf_pages(name)
    _warn_about_gaps(pages)
    return [p["text"] for p in pages]


def pdf_page(name, page):
    """One-based page with text, source, status, native_text, ocr_text and tables."""
    return _pdf_pages(name, _page_number(page))[0]


def pdf_tables(name, page=None):
    """Candidate tables as {page, source, rows} dictionaries. Cells are strings."""
    pages = _pdf_pages(name, page)
    _warn_about_gaps(pages)
    return [dict(page=p["page"], source=p["table_source"], rows=rows)
            for p in pages for rows in p["tables"]]


def text(name):
    """Read a PDF with page labels, Word body or UTF-8 text."""
    if name.lower().endswith(".pdf"):
        pages = _pdf_pages(name)
        if not any(p["text"] for p in pages):
            raise ValueError("No readable text found. OCR may not recognize these pages.")
        def labeled(p):
            label = "[Page {}]".format(p["page"])
            if p["status"] == "unreadable":
                return label + "\n[No readable text on this page]"
            if p["status"] == "incomplete":
                return label + "\n" + p["text"] + "\n[Scan incomplete. Text may be missing.]"
            return label + "\n" + p["text"]
        return "\n\n".join(labeled(p) for p in pages)
    if name.lower().endswith(".docx"):
        from zipfile import ZipFile
        from xml.etree import ElementTree
        with ZipFile(io.BytesIO(read(name))) as doc:
            root = ElementTree.fromstring(doc.read("word/document.xml"))
        w = "{http://schemas.openxmlformats.org/wordprocessingml/2006/main}"
        return "\n".join("".join(n.text or "" for n in p.iter(w+"t")) for p in root.iter(w+"p"))
    return read(name).decode("utf-8-sig")


def table(name, sheet=None):
    """Rows including headers. Excel formulas are returned as formulas, never computed."""
    if name.lower().endswith(".csv"):
        import csv
        return list(csv.reader(io.StringIO(text(name), newline="")))
    from openpyxl import load_workbook
    book = load_workbook(io.BytesIO(read(name)), read_only=True, data_only=False, keep_links=False)
    try:
        page = book[sheet] if sheet is not None else book.active
        return [list(row) for row in page.values]
    finally:
        book.close()


def workbook(name, sheets):
    """Create a formatted .xlsx from {sheet_name: [header_row, ...data_rows]}."""
    from xlsxwriter import Workbook
    out = io.BytesIO()
    with Workbook(out, {"in_memory": True, "strings_to_formulas": False, "strings_to_urls": False,
                        "default_date_format": "yyyy-mm-dd"}) as book:
        title = book.add_format({"bg_color": "#292733", "font_color": "#FFFFFF", "bold": True, "valign": "vcenter"})
        if not isinstance(sheets, dict) or not sheets:
            raise ValueError("Pass {sheet_name: [headers, row, ...]}")
        for key, rows in sheets.items():
            page = book.add_worksheet(key)
            page.freeze_panes(1, 0)
            page.set_row(0, 24)
            page.hide_gridlines(2)
            widths = {}
            for i, row in enumerate(rows):
                if isinstance(row, (dict, str, bytes)):
                    raise TypeError("Use a list for each row")
                for col, value in enumerate(row):
                    if page.write(i, col, value, title if not i else None) != 0:
                        raise ValueError("Cell exceeds spreadsheet limits")
                    widths[col] = max(widths.get(col, 12), min(46, len(str(value))+4))
            for col, width in widths.items():
                page.set_column(col, col, width)
    save(name, out)


def report(name, title, paragraphs):
    """Create a Word .docx with a title and paragraphs of plain text."""
    from xml.sax.saxutils import escape
    from zipfile import ZipFile, ZIP_DEFLATED
    if isinstance(paragraphs, str):
        paragraphs = paragraphs.splitlines()
    body = []
    for i, line in enumerate([title, *paragraphs]):
        text = str(line)
        if any(ord(ch) < 32 and ch not in "\n\r\t" or ch in "\ufffe\uffff" for ch in text):
            raise ValueError("Remove invalid control characters from the document")
        style = '<w:b/><w:sz w:val="36"/>' if i == 0 else '<w:sz w:val="23"/>'
        spacing = '<w:spacing w:after="180" w:line="288" w:lineRule="auto"/>'
        runs = "<w:br/>".join(f'<w:t xml:space="preserve">{escape(t)}</w:t>' for t in text.splitlines())
        body.append(f'<w:p><w:pPr>{spacing}</w:pPr><w:r><w:rPr>{style}</w:rPr>{runs}</w:r></w:p>')
    out = io.BytesIO()
    schemas = "http://schemas.openxmlformats.org/"
    with ZipFile(out, "w", compression=ZIP_DEFLATED) as doc:
        doc.writestr("[Content_Types].xml",
            f'<Types xmlns="{schemas}package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>')
        doc.writestr("_rels/.rels",
            f'<Relationships xmlns="{schemas}package/2006/relationships">'
            f'<Relationship Id="rId1" Type="{schemas}officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>')
        doc.writestr("word/document.xml",
            f'<w:document xmlns:w="{schemas}wordprocessingml/2006/main"><w:body>{"".join(body)}<w:sectPr/></w:body></w:document>')
    save(name, out)
