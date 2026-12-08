"""Read one seekable office file on stdin, emitting UTF-8 text only."""
import os
import posixpath
import sys
from xml.etree import ElementTree
from zipfile import ZipFile

format_name = sys.argv[1]
source = sys.stdin.buffer
if format_name == "doc" and os.pread(0, 5, 0).startswith(b"{\\rtf"):
    format_name = "rtf"

if format_name == "doc":
    os.execl("/usr/bin/antiword", "antiword", "-m", "UTF-8.txt", "-w", "0", "/proc/self/fd/0")
elif format_name in ("rtf", "odt", "epub"):
    os.execl("/usr/bin/pandoc", "pandoc", "--sandbox", "-f", format_name, "-t", "plain", "--wrap=none")
elif format_name == "ppt":
    os.execl("/usr/bin/catppt", "catppt", "-d", "utf-8", "/proc/self/fd/0")
elif format_name == "xlsx":
    from openpyxl import load_workbook
    workbook = load_workbook(source, read_only=True, data_only=True)
    try:
        for sheet in workbook.worksheets:
            print(sheet.title)
            for row in sheet.values:
                print("\t".join("" if value is None else str(value) for value in row))
    finally:
        workbook.close()
elif format_name == "xls":
    import xlrd
    workbook = xlrd.open_workbook(file_contents=source.read(), on_demand=True)
    for sheet in workbook.sheets():
        print(sheet.name)
        for row in sheet.get_rows():
            print("\t".join(str(cell.value) for cell in row))
elif format_name == "pptx":
    with ZipFile(source) as archive:
        presentation = ElementTree.fromstring(archive.read("ppt/presentation.xml"))
        relationships = ElementTree.fromstring(archive.read("ppt/_rels/presentation.xml.rels"))
        targets = {rel.attrib["Id"]: rel.attrib["Target"] for rel in relationships
                   if rel.get("Type", "").endswith("/slide") and rel.get("TargetMode") != "External"}
        for slide in presentation.findall("./{*}sldIdLst/{*}sldId"):
            ref = next(v for k, v in slide.attrib.items() if k.startswith("{") and k.endswith("}id"))
            target = posixpath.normpath(posixpath.join("ppt", targets[ref])).lstrip("/")
            slide_xml = ElementTree.fromstring(archive.read(target))
            for paragraph in slide_xml.iterfind(".//{*}p"):
                print("".join(run.text or "" for run in paragraph.iterfind(".//{*}t")))
else:
    raise ValueError("Unknown document format")
