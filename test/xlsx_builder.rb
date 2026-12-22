require "zlib"

# Builds a small synthetic xlsx in memory for the inspect_xlsx and XlsxPatch
# tests: two worksheets, shared strings, formulas with cached values and a
# calcChain, a list validation, an autofilter, a picture (drawing and PNG),
# sheet protection with unlocked inputs, workbook protection, a date column, a
# column style, a defined name, a merged range and an array formula.
module XlsxBuilder
  X = %(<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n)
  NS = 'xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" ' \
    'xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"'
  REL = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"

  module_function

  # The parts of the workbook, { name => content }, in zip order. Keyword
  # arguments replace whole parts or the first sheet's pieces.
  def parts(input_rows: input_rows_xml, protection: '<sheetProtection sheet="1" objects="1" scenarios="1" autoFilter="0"/>',
    calc_pr: '<calcPr calcId="191029"/>', extra_sheet1: "")
    {
      "[Content_Types].xml" => X + <<~XML.delete("\n"),
        <Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
        <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
        <Default Extension="xml" ContentType="application/xml"/>
        <Default Extension="png" ContentType="image/png"/>
        <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
        <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
        <Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
        <Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>
        <Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/>
        <Override PartName="/xl/calcChain.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.calcChain+xml"/>
        <Override PartName="/xl/drawings/drawing1.xml" ContentType="application/vnd.openxmlformats-officedocument.drawing+xml"/>
        <Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>
        </Types>
      XML
      "_rels/.rels" => X + <<~XML.delete("\n"),
        <Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
        <Relationship Id="rId1" Type="#{REL}/officeDocument" Target="xl/workbook.xml"/>
        <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>
        </Relationships>
      XML
      "docProps/core.xml" => X + '<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" ' \
        'xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:creator>synthetic</dc:creator></cp:coreProperties>',
      "xl/workbook.xml" => X + <<~XML.delete("\n"),
        <workbook #{NS}>
        <workbookPr/>
        <workbookProtection lockStructure="1"/>
        <bookViews><workbookView/></bookViews>
        <sheets><sheet name="Input" sheetId="1" r:id="rId1"/><sheet name="Total" sheetId="2" r:id="rId2"/></sheets>
        <definedNames><definedName name="lstCode">Input!$A$2:$A$10</definedName>
        <definedName name="_xlnm._FilterDatabase" localSheetId="0" hidden="1">Input!$A$1:$D$10</definedName></definedNames>
        #{calc_pr}
        </workbook>
      XML
      "xl/_rels/workbook.xml.rels" => X + <<~XML.delete("\n"),
        <Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
        <Relationship Id="rId1" Type="#{REL}/worksheet" Target="worksheets/sheet1.xml"/>
        <Relationship Id="rId2" Type="#{REL}/worksheet" Target="worksheets/sheet2.xml"/>
        <Relationship Id="rId3" Type="#{REL}/styles" Target="styles.xml"/>
        <Relationship Id="rId4" Type="#{REL}/sharedStrings" Target="sharedStrings.xml"/>
        <Relationship Id="rId5" Type="#{REL}/calcChain" Target="calcChain.xml"/>
        </Relationships>
      XML
      # xf 0: default, locked; 1: input, unlocked, yellow; 2: input date (14), unlocked;
      # 3: the style of column F, unlocked
      "xl/styles.xml" => X + <<~XML.delete("\n"),
        <styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
        <fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts>
        <fills count="3"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill>
        <fill><patternFill patternType="solid"><fgColor rgb="FFFFFF99"/></patternFill></fill></fills>
        <borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>
        <cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
        <cellXfs count="4">
        <xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>
        <xf numFmtId="0" fontId="0" fillId="2" borderId="0" xfId="0" applyFill="1" applyProtection="1"><protection locked="0"/></xf>
        <xf numFmtId="14" fontId="0" fillId="2" borderId="0" xfId="0" applyNumberFormat="1" applyFill="1" applyProtection="1"><protection locked="0"/></xf>
        <xf numFmtId="4" fontId="0" fillId="0" borderId="0" xfId="0" applyNumberFormat="1" applyProtection="1"><protection locked="0"/></xf>
        </cellXfs>
        <cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles>
        </styleSheet>
      XML
      "xl/sharedStrings.xml" => X + <<~XML.delete("\n"),
        <sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="5" uniqueCount="5">
        <si><t>Code</t></si><si><t>Amount</t></si><si><t>Tax</t></si><si><t>Date</t></si><si><t>high</t></si>
        </sst>
      XML
      "xl/worksheets/sheet1.xml" => X + <<~XML.delete("\n"),
        <worksheet #{NS}>
        <dimension ref="A1:H10"/>
        <sheetViews><sheetView workbookViewId="0"><pane ySplit="1" topLeftCell="A2" activePane="bottomLeft" state="frozen"/></sheetView></sheetViews>
        <sheetFormatPr defaultRowHeight="15"/>
        <cols><col min="6" max="6" width="12" style="3" customWidth="1"/></cols>
        <sheetData>
        <row r="1" spans="1:8"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c><c r="C1" t="s"><v>2</v></c><c r="D1" t="s"><v>3</v></c>
        <c r="E1" t="inlineStr"><is><t>Note</t></is></c><c r="G1" s="1"><v>5</v></c><c r="H1" s="1"/></row>
        #{input_rows}
        </sheetData>
        #{protection}
        <autoFilter ref="A1:D10"/>
        <mergeCells count="1"><mergeCell ref="G1:H1"/></mergeCells>
        <dataValidations count="1"><dataValidation type="list" allowBlank="1" showErrorMessage="1" sqref="A2:A10"><formula1>"high,low"</formula1></dataValidation></dataValidations>
        <pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/>
        <drawing r:id="rId1"/>
        #{extra_sheet1}
        </worksheet>
      XML
      "xl/worksheets/_rels/sheet1.xml.rels" => X + %(<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">) +
        %(<Relationship Id="rId1" Type="#{REL}/drawing" Target="../drawings/drawing1.xml"/></Relationships>),
      "xl/worksheets/sheet2.xml" => X + <<~XML.delete("\n"),
        <worksheet #{NS}>
        <dimension ref="A1:D3"/>
        <sheetData>
        <row r="1"><c r="A1"><f>SUM(Input!B2:B10)</f><v>10</v></c><c r="B1"><f>SUM(Input!C2:C10)</f><v>2.1</v></c><c r="D1"><f>COUNTA(Input!A2:A10)</f><v>1</v></c></row>
        <row r="2"><c r="A2" s="1"><v>2</v></c><c r="B2" s="1"><v>3</v></c><c r="C2"><f t="array" ref="C2:C3">A2:A3*B2</f><v>6</v></c></row>
        <row r="3"><c r="A3" s="1"><v>4</v></c><c r="C3"><v>12</v></c></row>
        </sheetData>
        </worksheet>
      XML
      "xl/calcChain.xml" => X + '<calcChain xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">' +
        (2..10).map { |r| %(<c r="C#{r}" i="1"/>) }.join + '<c r="A1" i="2"/><c r="B1"/><c r="D1"/><c r="C2"/></calcChain>',
      "xl/drawings/drawing1.xml" => X + <<~XML.delete("\n"),
        <xdr:wsDr xmlns:xdr="http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="#{REL}">
        <xdr:oneCellAnchor><xdr:from><xdr:col>5</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>0</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:from>
        <xdr:ext cx="952500" cy="952500"/>
        <xdr:pic><xdr:nvPicPr><xdr:cNvPr id="1" name="Logo"/><xdr:cNvPicPr/></xdr:nvPicPr>
        <xdr:blipFill><a:blip r:embed="rId1"/><a:stretch><a:fillRect/></a:stretch></xdr:blipFill>
        <xdr:spPr><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></xdr:spPr></xdr:pic><xdr:clientData/></xdr:oneCellAnchor>
        </xdr:wsDr>
      XML
      "xl/drawings/_rels/drawing1.xml.rels" => X + %(<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">) +
        %(<Relationship Id="rId1" Type="#{REL}/image" Target="../media/image1.png"/></Relationships>),
      "xl/media/image1.png" => png
    }
  end

  # Rows 2 to 10 of the first sheet: inputs in A, B and D (unlocked), a tax
  # formula in C. Row 2 holds values; the others are empty input cells.
  def input_rows_xml
    (2..10).map do |r|
      formula = %(<f>IF(A#{r}="high",B#{r}*0.21,B#{r}*0.09)</f>)
      if r == 2
        %(<row r="2" spans="1:4"><c r="A2" s="1" t="s"><v>4</v></c><c r="B2" s="1"><v>10</v></c>) +
          %(<c r="C2">#{formula}<v>2.1</v></c><c r="D2" s="2"><v>46023</v></c></row>)
      else
        %(<row r="#{r}" spans="1:4"><c r="A#{r}" s="1"/><c r="B#{r}" s="1"/>) +
          %(<c r="C#{r}">#{formula}<v>0</v></c><c r="D#{r}" s="2"/></row>)
      end
    end.join
  end

  # A 1x1 red PNG.
  def png
    chunk = ->(type, data) { [data.bytesize].pack("N") + type + data + [Zlib.crc32(type + data)].pack("N") }
    "\x89PNG\r\n\x1a\n".b + chunk.call("IHDR", [1, 1, 8, 2, 0, 0, 0].pack("NNCCCCC")) +
      chunk.call("IDAT", Zlib::Deflate.deflate("\x00\xff\x00\x00".b)) + chunk.call("IEND", "")
  end

  # A zip of `parts`: images stored, the rest deflated; with `descriptors`,
  # every entry is written the way a streaming writer does, its CRC and sizes
  # in a data descriptor after the data.
  def zip(parts, descriptors: false, comment: "")
    out = +"".b
    central = +"".b
    parts.each do |name, content|
      content = content.b
      name = name.b
      stored = name.end_with?(".png")
      data = stored ? content : Zlib::Deflate.new(Zlib::DEFAULT_COMPRESSION, -Zlib::MAX_WBITS).then { |z| z.deflate(content, Zlib::FINISH).tap { z.close } }
      method = stored ? 0 : 8
      crc = Zlib.crc32(content)
      flags = descriptors ? 0x0808 : 0x0800
      offset = out.bytesize
      header = descriptors ? [crc, data.bytesize, content.bytesize].map { 0 } : [crc, data.bytesize, content.bytesize]
      out << [0x04034b50, 20, flags, method, 0, 0x5A21, *header, name.bytesize, 0].pack("VvvvvvVVVvv") << name << data
      out << [0x08074b50, crc, data.bytesize, content.bytesize].pack("VVVV") if descriptors
      central << [0x02014b50, 20, 20, flags, method, 0, 0x5A21, crc, data.bytesize, content.bytesize,
        name.bytesize, 0, 0, 0, 0, 0, offset].pack("VvvvvvvVVVvvvvvVV") << name
    end
    cd_offset = out.bytesize
    out << central
    out << [0x06054b50, 0, 0, parts.size, parts.size, central.bytesize, cd_offset, comment.bytesize].pack("VvvvvVVv") << comment.b
  end

  # The zip with the inflated size of the workbook rels declared as 2^62, in a
  # zip64 extra field of its central directory entry.
  def with_huge_rels(bytes)
    bytes = bytes.dup
    name = "xl/_rels/workbook.xml.rels".b
    entry = bytes.rindex(name) - 46
    bytes[entry + 24, 4] = [0xffffffff].pack("V")
    bytes[entry + 30, 2] = [12].pack("v")
    bytes.insert(entry + 46 + name.size, [1, 8, 2**62].pack("vvQ<"))
    eocd = bytes.rindex("PK\x05\x06".b)
    bytes[eocd + 12, 4] = [bytes[eocd + 12, 4].unpack1("V") + 12].pack("V")
    bytes
  end

  # Every entry of a zip as { name => [compressed data, inflated content] }, read
  # from the central directory.
  def entries(bytes)
    bytes = bytes.b
    eocd = bytes.rindex("PK\x05\x06".b)
    count, _, cd_offset = bytes[eocd + 10, 10].unpack("vVV")
    pos = cd_offset
    list = Array.new(count) do
      method, = bytes[pos + 10, 2].unpack("v")
      csize, = bytes[pos + 20, 4].unpack("V")
      nl, el, cl = bytes[pos + 28, 6].unpack("vvv")
      offset, = bytes[pos + 42, 4].unpack("V")
      name = bytes[pos + 46, nl].force_encoding(Encoding::UTF_8)
      pos += 46 + nl + el + cl
      [name, offset, method, csize]
    end
    list.to_h do |name, offset, method, csize|
      lnl, lel = bytes[offset + 26, 4].unpack("vv")
      data = bytes[offset + 30 + lnl + lel, csize]
      content = (method == 8) ? Zlib::Inflate.new(-Zlib::MAX_WBITS).inflate(data) : data
      [name, [data, content.force_encoding(Encoding::UTF_8)]]
    end
  end
end
