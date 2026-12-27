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


def pdf(name):
    """List page texts, with empty strings for pages without readable text."""
    pages = _request("pages", name)
    if pages:
        return json.loads(pages)
    from pypdf import PdfReader
    doc = PdfReader(io.BytesIO(read(name)))
    if len(doc.pages) > 100:
        raise ValueError("Select a PDF up to 100 pages")
    return [page.extract_text() or "" for page in doc.pages]


def text(name):
    """Read a PDF with page labels, Word body or UTF-8 text."""
    if name.lower().endswith(".pdf"):
        pages = pdf(name)
        if not any(page.strip() for page in pages):
            raise ValueError("No readable text layer. Scanned pages may need OCR.")
        return "\n\n".join(f"[Page {i}]\n{page}" for i, page in enumerate(pages, 1))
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
