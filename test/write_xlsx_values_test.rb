require "minitest/autorun"
require "ironcalc"
require_relative "fixtures_helper"
require_relative "xlsx_builder"

class WriteXlsxValuesTest < Minitest::Test
  INPUT = 0
  TOTAL = 1
  SHEET1 = "xl/worksheets/sheet1.xml"
  SHEET2 = "xl/worksheets/sheet2.xml"
  WORKBOOK = "xl/workbook.xml"

  def workbook(**parts) = XlsxBuilder.zip(XlsxBuilder.parts(**parts))

  # Cells as [sheet, row, column, value].
  def write(bytes, *cells)
    IronCalc.write_xlsx_values(bytes, cells.map { |cell| %i[sheet row column value].zip(cell).to_h })
  end

  def load(bytes) = IronCalc.load_from_xlsx_bytes(bytes, "x", "en", "UTC", "en")

  def content(bytes, name) = XlsxBuilder.entries(bytes).fetch(name)[1]

  def cell(bytes, sheet, ref)
    content(bytes, sheet)[%r{<c r="#{ref}"[^>]*?(?:/>|>.*?</c>)}m]
  end

  def assert_refuses(problem, bytes, *cells)
    assert_equal problem, assert_raises(IronCalc::Error) { write(bytes, *cells) }.message
  end

  def test_writes_values
    {
      250 => '<c r="B3" s="1"><v>250</v></c>',
      12.75 => '<c r="B3" s="1"><v>12.75</v></c>',
      1e300 => '<c r="B3" s="1"><v>1e300</v></c>',
      true => '<c r="B3" s="1" t="b"><v>1</v></c>',
      nil => '<c r="B3" s="1"/>',
      "low" => '<c r="B3" s="1" t="inlineStr"><is><t xml:space="preserve">low</t></is></c>',
      "=1+1" => '<c r="B3" s="1" t="inlineStr"><is><t xml:space="preserve">=1+1</t></is></c>',
      " R&D <a>\r" => '<c r="B3" s="1" t="inlineStr"><is><t xml:space="preserve"> R&amp;D &lt;a&gt;&#13;</t></is></c>',
      "a_x0041_b" => '<c r="B3" s="1" t="str"><v>a_x005F_x0041_b</v></c>',
      "bell\a" => '<c r="B3" s="1" t="str"><v>bell_x0007_</v></c>'
    }.each do |value, xml|
      out = write(workbook, [INPUT, 3, 2, value])
      assert_equal xml, cell(out, SHEET1, "B3")
      read = load(out).get_cell_value_by_index(INPUT, 3, 2)
      value.nil? ? assert_nil(read) : assert_equal(value, read)
    end
  end

  def test_replaces_a_value
    out = write(workbook, [INPUT, 2, 1, "low"], [INPUT, 2, 2, nil], [INPUT, 2, 4, 1], [INPUT, 2, 4, 46082])
    assert_equal '<c r="A2" s="1" t="inlineStr"><is><t xml:space="preserve">low</t></is></c>', cell(out, SHEET1, "A2")
    assert_equal '<c r="B2" s="1"/>', cell(out, SHEET1, "B2")
    assert_equal '<c r="D2" s="2"><v>46082</v></c>', cell(out, SHEET1, "D2"), "the last value for a cell counts"
  end

  # Before, between and after the cells and rows there are.
  def test_adds_cells_and_rows
    parts = XlsxBuilder.parts
    parts[SHEET2] = parts[SHEET2].sub('<row r="3">', '<row r="5" s="1" customFormat="1">').gsub(/r="([AC])3"/, 'r="\15"')
    out = write(XlsxBuilder.zip(parts), [TOTAL, 1, 3, 1], [TOTAL, 1, 9, 2], [TOTAL, 4, 2, 3], [TOTAL, 5, 2, 4], [TOTAL, 9, 1, 5], [TOTAL, 9, 3, 6])
    rows = content(out, SHEET2).scan(/<row .*?<\/row>/m).map { |row| [row[/r="(\d+)"/, 1], row.scan(/<c r="([A-Z]+)/).join] }
    assert_equal [%w[1 ABCDI], %w[2 ABC], %w[4 B], %w[5 ABC], %w[9 AC]], rows
    assert_equal '<c r="B5" s="1"><v>4</v></c>', cell(out, SHEET2, "B5"), "the style of its row"
    assert_equal '<c r="A9"><v>5</v></c>', cell(out, SHEET2, "A9")
  end

  def test_a_new_cell_takes_the_style_of_its_row_or_column
    parts = XlsxBuilder.parts
    parts[SHEET2] = parts[SHEET2].sub('<row r="2">', '<row r="2" s="1" customFormat="1">').sub('<row r="3">', '<row r="5" s="1">').gsub(/r="([AC])3"/, 'r="\15"')
    out = write(XlsxBuilder.zip(parts), [INPUT, 5, 6, 1], [TOTAL, 2, 5, 2], [TOTAL, 4, 5, 3], [TOTAL, 5, 5, 4])
    assert_equal '<c r="F5" s="3"><v>1</v></c>', cell(out, SHEET1, "F5"), "its column has a style"
    assert_equal '<c r="E2" s="1"><v>2</v></c>', cell(out, SHEET2, "E2"), "its row has a style"
    assert_equal '<c r="E4"><v>3</v></c>', cell(out, SHEET2, "E4"), "the row before has a style"
    assert_equal '<c r="E5"><v>4</v></c>', cell(out, SHEET2, "E5"), "its row has a style that isn't applied"
  end

  # Value metadata, such as an error's, belongs to the value it came with.
  def test_replaces_formatted_text_and_a_value_with_metadata
    rich = '<is><r><rPr><rFont val="Calibri"/><family val="2"/></rPr><t>rich</t></r></is>'
    parts = XlsxBuilder.parts
    parts[SHEET2] = parts[SHEET2].sub('<c r="A2" s="1"><v>2</v></c>', %(<c r="A2" s="1" t="inlineStr">#{rich}</c>)).sub('<c r="B2" s="1"><v>3</v></c>', '<c r="B2" t="e" vm="1"><v>#VALUE!</v></c>')
    out = write(XlsxBuilder.zip(parts), [TOTAL, 2, 1, 5], [TOTAL, 2, 2, 6])
    assert_equal '<c r="A2" s="1"><v>5</v></c>', cell(out, SHEET2, "A2")
    assert_equal '<c r="B2"><v>6</v></c>', cell(out, SHEET2, "B2")
  end

  def test_an_empty_row_and_an_empty_sheet
    parts = XlsxBuilder.parts(input_rows: '<row r="6" ht="20" customHeight="1"/>')
    parts[SHEET2] = parts[SHEET2].sub(%r{<sheetData>.*</sheetData>}m, "<sheetData/>")
    out = write(XlsxBuilder.zip(parts), [INPUT, 6, 2, 7], [TOTAL, 4, 2, 7])
    assert_includes content(out, SHEET1), '<row r="6" ht="20" customHeight="1"><c r="B6"><v>7</v></c></row>'
    assert_includes content(out, SHEET2), '<sheetData><row r="4"><c r="B4"><v>7</v></c></row></sheetData>'
  end

  def test_keeps_everything_else
    [false, true].each do |descriptors|
      before = XlsxBuilder.zip(XlsxBuilder.parts, descriptors: descriptors, comment: "kept")
      out = write(before, [INPUT, 3, 2, 250])
      old, new = [before, out].map { XlsxBuilder.entries(_1) }
      assert_equal old.keys, new.keys
      assert_equal [WORKBOOK, SHEET1], old.keys.select { old[_1] != new[_1] }
      without = old[SHEET1][1].sub('<dimension ref="A1:H10"/>', "").sub('<row r="3" spans="1:4">', '<row r="3">')
      assert_equal without.sub('<c r="B3" s="1"/>', '<c r="B3" s="1"><v>250</v></c>'), new[SHEET1][1]
      assert out.end_with?("kept"), "the comment of the zip"
    end
  end

  def test_asks_for_a_recalculation
    {
      '<calcPr calcId="1" fullPrecision="0"/>' => '<calcPr calcId="1" fullPrecision="0" fullCalcOnLoad="1"/>',
      '<calcPr fullCalcOnLoad="0" calcId="1"></calcPr>' => '<calcPr calcId="1" fullCalcOnLoad="1"></calcPr>',
      "<calcPr x='a\"b'/>" => '<calcPr x="a&quot;b" fullCalcOnLoad="1"/>',
      "" => '<calcPr fullCalcOnLoad="1"/>'
    }.each do |before, after|
      out = write(workbook(calc_pr: before), [INPUT, 3, 2, 250])
      assert_includes content(out, WORKBOOK), "</definedNames>#{after}</workbook>"
    end
    parts = XlsxBuilder.parts(calc_pr: "<oleSize ref=\"A1\"/>")
    parts[WORKBOOK] = parts[WORKBOOK].sub(%r{<definedNames>.*</definedNames>}m, "<definedNames/>")
    out = write(XlsxBuilder.zip(parts), [INPUT, 3, 2, 250])
    assert_includes content(out, WORKBOOK), '<definedNames/><calcPr fullCalcOnLoad="1"/><oleSize'

    extension = '<extLst><ext xmlns:x14="urn:x"><x14:definedNames/><x14:calcPr/></ext></extLst>'
    out = write(workbook(calc_pr: extension), [INPUT, 3, 2, 250])
    assert_includes content(out, WORKBOOK), "</definedNames><calcPr fullCalcOnLoad=\"1\"/>#{extension}</workbook>"
  end

  # As some .NET libraries write it.
  def test_a_workbook_with_prefixed_tags
    parts = XlsxBuilder.parts
    [WORKBOOK, SHEET1, SHEET2].each do |name|
      parts[name] = parts[name].gsub(%r{<(/?)([a-zA-Z])}, '<\1x:\2').sub("xmlns=", "xmlns:x=")
    end
    out = write(XlsxBuilder.zip(parts), [TOTAL, 2, 1, "a"], [TOTAL, 8, 1, 7])
    assert_includes content(out, SHEET2), '<x:row r="8"><x:c r="A8"><x:v>7</x:v></x:c></x:row></x:sheetData>'
    assert_includes content(out, WORKBOOK), '<x:calcPr calcId="191029" fullCalcOnLoad="1"/>'
    assert_equal ["a", 7.0], [2, 8].map { load(out).get_cell_value_by_index(TOTAL, _1, 1) }
  end

  def test_rows_and_cells_without_a_number_come_after_the_one_before
    parts = XlsxBuilder.parts
    parts[SHEET2] = parts[SHEET2].sub(%r{<sheetData>.*</sheetData>}m, "<sheetData><row><c/><c><v>1</v></c></row><row r=\"4\"/><row><c><v>2</v></c></row></sheetData>")
    out = write(XlsxBuilder.zip(parts), [TOTAL, 1, 2, 10], [TOTAL, 1, 3, 11], [TOTAL, 3, 1, 12], [TOTAL, 5, 1, 13])
    assert_includes content(out, SHEET2), '<row><c/><c><v>10</v></c><c r="C1"><v>11</v></c></row><row r="3"><c r="A3"><v>12</v></c></row><row r="4"/><row><c><v>13</v></c></row>'
  end

  # Which it doesn't allow, but it shouldn't end the process either.
  def test_a_dimension_after_the_cells
    parts = XlsxBuilder.parts
    parts[SHEET2] = parts[SHEET2].sub('<dimension ref="A1:D3"/>', "").sub("</sheetData>", '</sheetData><dimension ref="A1:D3"/>')
    assert_includes content(write(XlsxBuilder.zip(parts), [TOTAL, 8, 1, 7]), SHEET2), '</row></sheetData><dimension ref="A1:D3"/>'
  end

  def test_a_form_control
    anchor = '<controls><control name="a" shapeId="1"><anchor><from><xdr:col xmlns:xdr="d">1</xdr:col><xdr:row xmlns:xdr="d">1</xdr:row></from></anchor></control></controls>'
    parts = XlsxBuilder.parts
    parts[SHEET2] = parts[SHEET2].sub("</worksheet>", "#{anchor}</worksheet>")
    assert_includes content(write(XlsxBuilder.zip(parts), [TOTAL, 8, 1, 7]), SHEET2), "<v>7</v></c></row></sheetData>#{anchor}</worksheet>"
  end

  def test_a_byte_order_mark
    parts = XlsxBuilder.parts
    [WORKBOOK, SHEET2].each { parts[_1] = "\uFEFF#{parts[_1]}" }
    assert_equal 7.0, load(write(XlsxBuilder.zip(parts), [TOTAL, 2, 1, 7])).get_cell_value_by_index(TOTAL, 2, 1)
  end

  def test_refuses_a_formula_cell
    assert_refuses "Total: A1 holds a formula", workbook, [TOTAL, 1, 1, 5]
    assert_refuses "Total: B1 holds a formula", workbook, [TOTAL, 1, 2, nil]
  end

  def test_refuses_what_is_not_a_cell_or_a_value
    assert_refuses "there is no sheet 2", workbook, [2, 1, 1, 5]
    assert_refuses "there is no cell at row 0, column 1", workbook, [INPUT, 0, 1, 5]
    assert_refuses "there is no cell at row 1, column 16385", workbook, [INPUT, 1, 16_385, 5]
    assert_refuses "a cell can't hold NaN", workbook, [INPUT, 3, 2, Float::NAN]
    assert_refuses "a value must be a number, a String, true, false or nil", workbook, [INPUT, 3, 2, [1]]
  end

  def test_refuses_a_file_it_cannot_write_to
    sheet = XlsxBuilder.parts[SHEET2]
    {
      "Total: it has no place for cells" => sheet.sub(%r{<sheetData>.*</sheetData>}m, ""),
      "Total: its cells aren't numbered in order" => sheet.sub(%r{(<c r="A2".*?</c>)(<c r="B2".*?</c>)}, '\2\1'),
      "Total: its rows aren't numbered in order" => sheet.sub(%r{(<row r="2".*?</row>)(<row r="3".*?</row>)}, '\2\1')
    }.each do |problem, xml|
      refute_equal sheet, xml
      assert_refuses problem, XlsxBuilder.zip(XlsxBuilder.parts.merge(SHEET2 => xml)), [TOTAL, 8, 1, 1]
    end
    encrypted = workbook
    encrypted.setbyte(encrypted.rindex("PK\x01\x02".b) + 8, 1)
    assert_refuses "xl/media/image1.png is encrypted", encrypted, [INPUT, 3, 2, 1]
    assert_match(/not a readable zip/, assert_raises(IronCalc::Error) { write("no zip", [0, 1, 1, 1]) }.message)
  end

  # Two sheets that share a file would both change, or lose one of the values.
  def test_refuses_sheets_that_share_a_file
    parts = XlsxBuilder.parts
    parts[WORKBOOK] = parts[WORKBOOK].sub('r:id="rId1"', 'r:id="rId2"')
    assert_refuses 'sheet "Total" has no file of its own: xl/worksheets/sheet2.xml', XlsxBuilder.zip(parts), [INPUT, 2, 1, 1]
  end

  # Writing into the file and loading it gives what the engine has after loading
  # it and setting the same values, but for the quote prefix that it drops from
  # the style of a text cell that becomes a number. Cells inside an array formula
  # or a merged range are left out.
  def test_gives_what_the_engine_gives_on_its_own_test_workbooks
    dir = FixturesHelper.dir or skip "engine fixtures not available"
    written = Dir[File.join(dir, "**", "*.xlsx")].count do |path|
      bytes = File.binread(path)
      model = load(bytes)
      taken = model.get_worksheets_properties.each_index.to_h { |sheet| [sheet, array_ranges(bytes, sheet) + merged_ranges(model, sheet)] }
      free = ->(sheet, row, column) { taken[sheet].none? { |rows, columns| rows.cover?(row) && columns.cover?(column) } }
      cells = model.get_all_cells.map { _1.values_at(:index, :row, :column) }
      plain = cells.select { |at| free.call(*at) && !model.get_cell_formula(*at) && %i[number text].include?(model.get_cell_type(*at)) }
      next if plain.empty?
      sheet, row, column = plain.last
      # Three that are there, one at the end of a row, and one in a new row.
      places = [plain.first, plain[plain.size / 2], plain.last, [sheet, row, column + 200], [sheet, 60_000, column]].uniq.select { free.call(*_1) }
      changes = places.each_with_index.map { |at, index| [*at, 1000 + index] }
      changes.each { model.update_cell_with_number(*_1) }
      out = load(write(bytes, *changes))
      (cells + places).uniq.each do |at|
        next if model.get_cell_formula(*at)
        expected, actual = [model, out].map { [_1.get_cell_value_by_index(*at), _1.get_style_for_cell(*at).except(:quote_prefix)] }
        assert_equal expected, actual, "#{path} #{at}"
      end
    end
    assert_operator written, :>, 200
  end

  # As rows and columns.
  def array_ranges(bytes, sheet)
    file = IronCalc.inspect_xlsx(bytes)[:sheets][sheet][:file]
    content(bytes, file).scan(/<f t="array"[^>]* ref="([A-Z]+)(\d+)(?::([A-Z]+)(\d+))?"/).map do |c1, r1, c2, r2|
      [r1.to_i..(r2 || r1).to_i, IronCalc.column_to_number(c1)..IronCalc.column_to_number(c2 || c1)]
    end
  end

  def merged_ranges(model, sheet)
    model.get_merged_cells(sheet).map { |c| [c[:row]...c[:row] + c[:height], c[:column]...c[:column] + c[:width]] }
  end
end
