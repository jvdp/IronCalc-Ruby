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

  # An xlsx in which the block changed the XML of the named files.
  def workbook(*names, **pieces)
    parts = XlsxBuilder.parts(**pieces)
    names.each { |name| parts[name] = yield parts[name] }
    XlsxBuilder.zip(parts)
  end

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
    row = '<row r="5" s="1" customFormat="1"><c r="A5"/><c r="C5"/></row>'
    bytes = workbook(SHEET2) { |xml| xml.sub(%r{<row r="3">.*?</row>}, row) }
    out = write(bytes, [TOTAL, 1, 3, 1], [TOTAL, 1, 9, 2], [TOTAL, 4, 2, 3], [TOTAL, 5, 2, 4], [TOTAL, 9, 1, 5], [TOTAL, 9, 3, 6])
    rows = content(out, SHEET2).scan(/<row .*?<\/row>/m).map { |row| [row[/r="(\d+)"/, 1], row.scan(/<c r="([A-Z]+)/).join] }
    assert_equal [%w[1 ABCDI], %w[2 ABC], %w[4 B], %w[5 ABC], %w[9 AC]], rows
    assert_equal '<c r="B5" s="1"><v>4</v></c>', cell(out, SHEET2, "B5"), "the style of its row"
    assert_equal '<c r="A9"><v>5</v></c>', cell(out, SHEET2, "A9")
  end

  def test_a_new_cell_takes_the_style_of_its_row_or_column
    rows = '<row r="2" s="1" customFormat="1"/><row r="5" s="1"/>'
    bytes = workbook(SHEET2) { |xml| xml.sub(%r{<row r="2">.*</row>}, rows) }
    out = write(bytes, [INPUT, 5, 6, 1], [TOTAL, 2, 5, 2], [TOTAL, 4, 5, 3], [TOTAL, 5, 5, 4])
    assert_equal '<c r="F5" s="3"><v>1</v></c>', cell(out, SHEET1, "F5"), "its column has a style"
    assert_equal '<c r="E2" s="1"><v>2</v></c>', cell(out, SHEET2, "E2"), "its row has a style"
    assert_equal '<c r="E4"><v>3</v></c>', cell(out, SHEET2, "E4"), "the row before has a style"
    assert_equal '<c r="E5"><v>4</v></c>', cell(out, SHEET2, "E5"), "its row has a style that isn't applied"
  end

  # Value metadata, such as an error's, belongs to the value it came with.
  def test_replaces_formatted_text_and_a_value_with_metadata
    rich = '<is><r><rPr><rFont val="Calibri"/><family val="2"/></rPr><t>rich</t></r></is>'
    bytes = workbook(SHEET2) do |xml|
      xml.sub('<c r="A2" s="1"><v>2</v></c>', %(<c r="A2" s="1" t="inlineStr">#{rich}</c>))
        .sub('<c r="B2" s="1"><v>3</v></c>', '<c r="B2" t="e" vm="1"><v>#VALUE!</v></c>')
    end
    out = write(bytes, [TOTAL, 2, 1, 5], [TOTAL, 2, 2, 6])
    assert_equal '<c r="A2" s="1"><v>5</v></c>', cell(out, SHEET2, "A2")
    assert_equal '<c r="B2"><v>6</v></c>', cell(out, SHEET2, "B2")
  end

  def test_an_empty_row_and_an_empty_sheet
    row = '<row r="6" ht="20" customHeight="1"/>'
    bytes = workbook(SHEET2, input_rows: row, protection: "") { |xml| xml.sub(%r{<sheetData>.*</sheetData>}, "<sheetData/>") }
    out = write(bytes, [INPUT, 6, 2, 7], [TOTAL, 4, 2, 7])
    assert_includes content(out, SHEET1), '<row r="6" ht="20" customHeight="1"><c r="B6"><v>7</v></c></row>'
    assert_includes content(out, SHEET2), '<sheetData><row r="4"><c r="B4"><v>7</v></c></row></sheetData>'
  end

  def test_keeps_everything_else
    [false, true].each do |descriptors|
      before = XlsxBuilder.zip(XlsxBuilder.parts, descriptors: descriptors, comment: "kept")
      out = write(before, [INPUT, 3, 2, 250])
      old, new = [before, out].map { XlsxBuilder.entries(_1) }
      assert_equal old.keys, new.keys
      assert_equal [WORKBOOK, SHEET1, SHEET2], old.keys.select { old[_1] != new[_1] }
      expected = without_results(content(before, SHEET1))
        .sub('<dimension ref="A1:H10"/>', "")
        .sub('<row r="3" spans="1:4">', '<row r="3">')
        .sub('<c r="B3" s="1"/>', '<c r="B3" s="1"><v>250</v></c>')
      assert_equal expected, content(out, SHEET1)
      # C3 is filled by the array formula in C2.
      expected = without_results(content(before, SHEET2)).sub('<c r="C3"><v>12</v></c>', '<c r="C3"></c>')
      assert_equal expected, content(out, SHEET2)
      assert out.end_with?("kept"), "the comment of the zip"
    end
  end

  def without_results(xml) = xml.gsub(%r{</f><v>[^<]*</v>}, "</f><v></v>")

  def test_leaves_out_the_results_of_formulas
    data_table = '<c r="A20"><f t="dataTable" ref="A20:B20" r1="A1"/><v>5</v></c><c r="B20"><v>6</v></c>'
    {
      '<c r="A20" t="str" vm="1"><f>A1&amp;"x"</f><v>old</v></c>' => '<c r="A20"><f>A1&amp;"x"</f><v></v></c>',
      '<c r="A20" t="e"><f t="shared" si="0"/><v>#N/A</v></c>' => '<c r="A20"><f t="shared" si="0"/><v></v></c>',
      '<c r="A20"><f>1</f></c>' => '<c r="A20"><f>1</f></c>',
      data_table => data_table
    }.each do |before, after|
      bytes = workbook(SHEET2) { |xml| xml.sub("</sheetData>", "<row r=\"20\">#{before}</row></sheetData>") }
      out = write(bytes, [INPUT, 3, 2, 1])
      assert_includes content(out, SHEET2), "<row r=\"20\">#{after}</row>"
    end
  end

  # Such as the date of the first entry, =IF(A1="","",IF(B1=0,NOW(),B1)).
  def test_keeps_the_results_of_circular_formulas
    bytes = workbook(WORKBOOK) { |xml| xml.sub("<calcPr", '<calcPr iterate="1"') }
    assert_equal content(bytes, SHEET2), content(write(bytes, [INPUT, 3, 2, 1]), SHEET2)
  end

  def test_the_results_of_unusual_formulas
    {
      "<c r=\"A20\"><f/><v>5</v></c>" => "<c r=\"A20\"><f/><v>5</v></c>",
      "<c r=\"A20\"><f></f><v>5</v></c>" => "<c r=\"A20\"><f></f><v>5</v></c>",
      "<c r=\"A20\" t=\"inlineStr\"><f>A1</f><is><t>old</t></is></c>" => "<c r=\"A20\"><f>A1</f><v></v></c>",
      "<c r=\"A20\"><f t=\"array\" ref=\"A20:B20\">C1:D1</f><v>5</v></c><c r=\"B20\"><f ca=\"1\"/><v>6</v></c>" =>
        "<c r=\"A20\"><f t=\"array\" ref=\"A20:B20\">C1:D1</f><v></v></c><c r=\"B20\"><f ca=\"1\"/><v></v></c>"
    }.each do |before, after|
      bytes = workbook(SHEET2) { |xml| xml.sub("</sheetData>", "<row r=\"20\">#{before}</row></sheetData>") }
      assert_includes content(write(bytes, [INPUT, 3, 2, 1]), SHEET2), "<row r=\"20\">#{after}</row>"
    end
  end

  def test_keeps_the_results_when_nothing_changes
    assert_equal content(workbook, SHEET2), content(write(workbook), SHEET2)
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
  end

  def test_asks_for_a_recalculation_in_the_right_place
    bytes = workbook(WORKBOOK, calc_pr: '<oleSize ref="A1"/>') do |xml|
      xml.sub(%r{<definedNames>.*</definedNames>}, "<definedNames/>")
    end
    out = write(bytes, [INPUT, 3, 2, 250])
    assert_includes content(out, WORKBOOK), '<definedNames/><calcPr fullCalcOnLoad="1"/><oleSize'

    extension = '<extLst><ext xmlns:x14="urn:x"><x14:definedNames/><x14:calcPr/></ext></extLst>'
    out = write(workbook(calc_pr: extension), [INPUT, 3, 2, 250])
    assert_includes content(out, WORKBOOK), "</definedNames><calcPr fullCalcOnLoad=\"1\"/>#{extension}</workbook>"
  end

  # As some .NET libraries write it.
  def test_a_workbook_with_prefixed_tags
    bytes = workbook(WORKBOOK, SHEET1, SHEET2) do |xml|
      xml.gsub(%r{<(/?)([a-zA-Z])}, '<\1x:\2').sub("xmlns=", "xmlns:x=")
    end
    out = write(bytes, [TOTAL, 2, 1, "a"], [TOTAL, 8, 1, 7])
    assert_includes content(out, SHEET2), '<x:row r="8"><x:c r="A8"><x:v>7</x:v></x:c></x:row></x:sheetData>'
    assert_includes content(out, SHEET2), "</x:f><x:v></x:v></x:c>"
    assert_includes content(out, WORKBOOK), '<x:calcPr calcId="191029" fullCalcOnLoad="1"/>'
    assert_equal ["a", 7.0], [2, 8].map { load(out).get_cell_value_by_index(TOTAL, _1, 1) }
  end

  def test_rows_and_cells_without_a_number_come_after_the_one_before
    rows = '<row><c/><c><v>1</v></c></row><row r="4"/><row><c><v>2</v></c></row>'
    bytes = workbook(SHEET2) { |xml| xml.sub(%r{<row.*</row>}, rows) }
    out = write(bytes, [TOTAL, 1, 2, 10], [TOTAL, 1, 3, 11], [TOTAL, 3, 1, 12], [TOTAL, 5, 1, 13])
    assert_includes content(out, SHEET2), '<row><c/><c><v>10</v></c><c r="C1"><v>11</v></c></row><row r="3"><c r="A3"><v>12</v></c></row><row r="4"/><row><c><v>13</v></c></row>'
  end

  # The format doesn't allow this, but it shouldn't crash the process.
  def test_a_dimension_after_the_cells
    dimension = '<dimension ref="A1:D3"/>'
    bytes = workbook(SHEET2) { |xml| xml.sub(dimension, "").sub("</sheetData>", "</sheetData>#{dimension}") }
    assert_includes content(write(bytes, [TOTAL, 8, 1, 7]), SHEET2), "</row></sheetData>#{dimension}"
  end

  def test_a_form_control
    anchor = '<controls><control name="a" shapeId="1"><anchor><from><xdr:col xmlns:xdr="d">1</xdr:col><xdr:row xmlns:xdr="d">1</xdr:row></from></anchor></control></controls>'
    bytes = workbook(SHEET2) { |xml| xml.sub("</worksheet>", "#{anchor}</worksheet>") }
    assert_includes content(write(bytes, [TOTAL, 8, 1, 7]), SHEET2), "<v>7</v></c></row></sheetData>#{anchor}</worksheet>"
  end

  def test_a_byte_order_mark
    bytes = workbook(WORKBOOK, SHEET2) { |xml| "\uFEFF#{xml}" }
    assert_equal 7.0, load(write(bytes, [TOTAL, 2, 1, 7])).get_cell_value_by_index(TOTAL, 2, 1)
  end

  def test_refuses_a_formula_cell
    assert_refuses "Total: A1 holds a formula", workbook, [TOTAL, 1, 1, 5]
    assert_refuses "Total: B1 holds a formula", workbook, [TOTAL, 1, 2, nil]
  end

  def test_refuses_a_covered_cell_of_a_merged_range
    assert_refuses "Input: H1 is inside a merged range", workbook, [INPUT, 1, 8, 1]
    assert_equal '<c r="G1" s="1"><v>6</v></c>', cell(write(workbook, [INPUT, 1, 7, 6]), SHEET1, "G1")
  end

  def test_refuses_a_cell_inside_an_array_formula
    assert_refuses "Total: C3 is inside an array formula's range", workbook, [TOTAL, 3, 3, 1]
    data_table = workbook(SHEET2) { |xml| xml.sub('t="array" ref="C2:C3"', 't="dataTable" ref="C2:D3" r1="A1"') }
    assert_refuses "Total: D3 is inside an array formula's range", data_table, [TOTAL, 3, 4, 1]
  end

  # New cells take the style of their column, and that of F isn't locked.
  def test_refuses_locked_cells_on_a_protected_sheet
    assert_refuses "Input: A1 is locked on a protected sheet", workbook, [INPUT, 1, 1, "x"]
    assert_refuses "Input: E2 is locked on a protected sheet", workbook, [INPUT, 2, 5, 1]
    write(workbook, [INPUT, 2, 6, 1], [INPUT, 40, 6, 1])
    ["", '<sheetProtection sheet="0"/>', "<sheetProtection/>"].each { write(workbook(protection: _1), [INPUT, 1, 1, "x"]) }
  end

  # The style of such a row is style 0, not that of the column.
  def test_a_row_with_its_own_style_but_no_number_for_it
    bytes = workbook(SHEET1) { |xml| xml.sub('<row r="2"', '<row r="2" customFormat="1"') }
    assert_refuses "Input: F2 is locked on a protected sheet", bytes, [INPUT, 2, 6, 1]
  end

  def test_all_cells_are_locked_without_cell_styles
    ["", "<cellXfs/>"].each do |styles|
      bytes = workbook("xl/styles.xml") { |xml| xml.sub(%r{<cellXfs.*</cellXfs>}m, styles) }
      assert_refuses "Input: B3 is locked on a protected sheet", bytes, [INPUT, 3, 2, 1]
    end
  end

  # Total!A2:B3 as a table, given by a path from the sheet or from the top.
  def with_table(target: "../tables/table1.xml", attributes: "", links: 1, padding: "")
    parts = XlsxBuilder.parts
    parts["xl/worksheets/_rels/sheet2.xml.rels"] = %(<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">) +
      %(<Relationship Id="rId1" Type="#{XlsxBuilder::REL}/table" Target="#{target}"/>) * links + "</Relationships>"
    parts["xl/tables/table1.xml"] = %(<table #{XlsxBuilder::NS} id="1" name="T" ref="A2:B3"#{attributes}><tableColumns count="2"/>#{padding}</table>)
    XlsxBuilder.zip(parts)
  end

  def test_refuses_a_table_header
    ["../tables/table1.xml", "./../tables/table1.xml", "/xl/tables/table1.xml"].each do |target|
      bytes = with_table(target: target)
      assert_refuses "Total: B2 is a table's column header", bytes, [TOTAL, 2, 2, "x"]
      write(bytes, [TOTAL, 3, 2, 1], [TOTAL, 2, 4, 1], [TOTAL, 1, 5, 1])
    end
    write(with_table(attributes: ' headerRowCount="0"'), [TOTAL, 2, 2, 1])
    assert_refuses "Total: B2 is a table's column header", with_table(attributes: ' headerRowCount="2147483647"'), [TOTAL, 2, 2, 1]
  end

  # Made by Excel, at A3:B13.
  def test_refuses_a_cell_inside_a_pivot_table
    path = FixturesHelper.fixture("example.xlsx") or skip "engine fixtures not available"
    bytes = File.binread(path)
    sheet = IronCalc.inspect_xlsx(bytes)[:sheets].index { _1[:name] == "Sheet4" }
    assert_refuses "Sheet4: A3 is inside a pivot table", bytes, [sheet, 3, 1, 1]
    assert_refuses "Sheet4: B13 is inside a pivot table", bytes, [sheet, 13, 2, 1]
    write(bytes, [sheet, 2, 1, 1], [sheet, 14, 1, 1], [sheet, 3, 3, 1])
  end

  def test_a_table_with_alt_text
    alt_text = '<extLst><ext uri="{504A1905-F514-4f6f-8877-14C23A59335A}" xmlns:x14="urn:x14"><x14:table altText="a"/></ext></extLst>'
    bytes = with_table(padding: alt_text)
    write(bytes, [TOTAL, 3, 2, 1])
    assert_refuses "Total: B2 is a table's column header", bytes, [TOTAL, 2, 2, "x"]
  end

  # One read of this table takes some milliseconds, a thousand take seconds.
  def test_many_links_to_a_table_take_no_time
    bytes = with_table(links: 1000, padding: " " * 5_000_000)
    assert_quick { write(bytes, [TOTAL, 3, 2, 1]) }
  end

  # Excel counts UTF-16 units, so most emoji count twice.
  def test_refuses_text_that_is_too_long
    assert_refuses "Input: A3 can't hold more than 32767 characters", workbook, [INPUT, 3, 1, "x" * 32_768]
    assert_refuses "Input: A3 can't hold more than 32767 characters", workbook, [INPUT, 3, 1, "😀" * 16_384]
    write(workbook, [INPUT, 3, 1, "x" * 32_767])
  end

  def test_refuses_what_is_not_a_cell_or_a_value
    assert_refuses "there is no sheet 2", workbook, [2, 1, 1, 5]
    assert_refuses "there is no cell at row 0, column 1", workbook, [INPUT, 0, 1, 5]
    assert_refuses "there is no cell at row 1, column 16385", workbook, [INPUT, 1, 16_385, 5]
    assert_refuses "Input: B3 can't hold NaN", workbook, [INPUT, 3, 2, Float::NAN]
    assert_refuses "a value must be a number, a String, true, false or nil", workbook, [INPUT, 3, 2, [1]]
  end

  def test_refuses_a_file_it_cannot_write_to
    {
      "Total: it has no place for cells" => [%r{<sheetData>.*</sheetData>}, ""],
      "Total: its cells aren't numbered in order" => [%r{(<c r="A2".*?</c>)(<c r="B2".*?</c>)}, '\2\1'],
      "Total: its rows aren't numbered in order" => [%r{(<row r="2".*?</row>)(<row r="3".*?</row>)}, '\2\1']
    }.each do |problem, change|
      assert_refuses problem, workbook(SHEET2) { |xml| xml.sub(*change) }, [TOTAL, 8, 1, 1]
    end
    # Marks the last file in the zip as encrypted.
    encrypted = workbook
    encrypted.setbyte(encrypted.rindex("PK\x01\x02".b) + 8, 1)
    assert_refuses "xl/media/image1.png is encrypted", encrypted, [INPUT, 3, 2, 1]
    assert_raises(IronCalc::Error) { IronCalc.check_xlsx_values(encrypted, []) }
    assert_match(/not a readable zip/, assert_raises(IronCalc::Error) { write("no zip", [0, 1, 1, 1]) }.message)
  end

  def test_refuses_a_damaged_sheet
    {
      "Total: a tag isn't closed" => ->(xml) { xml.sub("</sheetData></worksheet>", "") },
      "Total: its tags aren't in the usual order" => ->(xml) { xml.sub("</sheetData>", '</sheetData><sheetData><row r="8"/></sheetData>') }
    }.each { |problem, damage| assert_refuses problem, workbook(SHEET2, &damage), [TOTAL, 2, 1, 1], [TOTAL, 9, 1, 1] }
  end

  def assert_quick
    start = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    yield
    assert_operator Process.clock_gettime(Process::CLOCK_MONOTONIC) - start, :<, 0.5
  end

  def test_many_duplicate_attributes_take_no_time
    bytes = workbook(WORKBOOK) { |xml| xml.sub("<calcPr", "<calcPr#{' a="1"' * 50_000}") }
    assert_quick { write(bytes, [INPUT, 3, 2, 1]) }
  end

  def test_keeps_the_attributes_of_the_sheet_data
    out = write(workbook(SHEET2) { |xml| xml.sub("<sheetData>", '<sheetData xmlns:a="urn:a">') }, [TOTAL, 2, 1, 1])
    assert_includes content(out, SHEET2), '<sheetData xmlns:a="urn:a"><row r="1">'
  end

  # Two sheets that share a file would both change, or lose one of the values.
  def test_refuses_sheets_that_share_a_file
    bytes = workbook(WORKBOOK) { |xml| xml.sub('r:id="rId1"', 'r:id="rId2"') }
    assert_refuses 'sheet "Total" has no file of its own: xl/worksheets/sheet2.xml', bytes, [INPUT, 2, 1, 1]
  end

  # Writing into the file and calculating it gives what the engine has after
  # setting the same values.
  def test_gives_what_the_engine_gives_on_its_own_test_workbooks
    dir = FixturesHelper.dir or skip "engine fixtures not available"
    written = Dir[File.join(dir, "**", "*.xlsx")].count do |path|
      bytes = File.binread(path)
      model = load(bytes)
      next if gives_something_else_each_time?(model)
      changes = cells_to_write(bytes, model).zip(1000..).map { |cell, value| [*cell, value] }
      changes.each { model.update_cell_with_number(*_1) }
      out = load(write(bytes, *changes))
      [model, out].each(&:evaluate)
      all_cells(model).each { |cell| assert_equal value_and_style(model, cell), value_and_style(out, cell), "#{path} #{cell}" }
      changes.any?
    end
    assert_operator written, :>, 200
  end

  # Three cells that hold a number or text, one at the end of a row, and one in a
  # new row, each as [sheet, row, column].
  def cells_to_write(bytes, model)
    covered = covered_cells(bytes, model)
    filled = cells_without_formula(model).select { %i[number text].include?(model.get_cell_type(*_1)) } - covered
    return [] if filled.empty?
    sheet, row, column = filled.last
    cells = [filled.first, filled[filled.size / 2], filled.last, [sheet, row, column + 200], [sheet, 60_000, column]]
    cells.uniq - covered
  end

  def all_cells(model)
    model.get_all_cells.map { _1.values_at(:index, :row, :column) }
  end

  def gives_something_else_each_time?(model)
    all_cells(model).any? { model.get_cell_formula(*_1)&.match?(/\b(NOW|TODAY|RAND\w*)\(/) }
  end

  def cells_without_formula(model)
    all_cells(model).reject { model.get_cell_formula(*_1) }
  end

  # Text such as '123 has a quote prefix in its style. The engine drops that when
  # the cell becomes a number.
  def value_and_style(model, cell)
    [model.get_cell_value_by_index(*cell), model.get_style_for_cell(*cell).except(:quote_prefix)]
  end

  # The cells inside an array formula or a merged range, and those of a table's
  # header or a pivot table on any sheet.
  def covered_cells(bytes, model)
    tables = table_headers(bytes) + ranges_in(bytes, %r{\Axl/pivotTables/[^/]+\z}, "location")
    model.get_worksheets_properties.each_index.flat_map do |sheet|
      ranges = array_ranges(bytes, sheet) + merged_ranges(model, sheet) + tables
      ranges.flat_map { |rows, columns| [sheet].product([*rows], [*columns]) }
    end
  end

  def array_ranges(bytes, sheet)
    file = IronCalc.inspect_xlsx(bytes)[:sheets][sheet][:file]
    content(bytes, file).scan(/<f t="array"[^>]* ref="([^"]+)"/).map { |(range)| rows_and_columns(range) }
  end

  def table_headers(bytes)
    ranges_in(bytes, %r{\Axl/tables/}, "table").map { |rows, columns| [[rows.first], columns] }
  end

  # The range of a tag in each of these files.
  def ranges_in(bytes, files, tag)
    contents = XlsxBuilder.entries(bytes).filter_map { |name, (_, xml)| xml if name.match?(files) }
    contents.map { |xml| rows_and_columns(xml[/<#{tag} [^>]*?\bref="([^"]+)"/, 1]) }
  end

  def rows_and_columns(range)
    first, last = range.split(":").values_at(0, -1).map { IronCalc.parse_reference_a1(_1) }
    [first[:row]..last[:row], first[:column]..last[:column]]
  end

  def merged_ranges(model, sheet)
    model.get_merged_cells(sheet).map { |c| [c[:row]...c[:row] + c[:height], c[:column]...c[:column] + c[:width]] }
  end
end
