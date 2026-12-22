require "minitest/autorun"
require "ironcalc"
require_relative "xlsx_builder"

class InspectXlsxTest < Minitest::Test
  def inspect_parts(parts = XlsxBuilder.parts)
    IronCalc.inspect_xlsx(XlsxBuilder.zip(parts))
  end

  def test_lists_the_entries_and_the_sheets
    bytes = XlsxBuilder.zip(XlsxBuilder.parts)
    inspection = IronCalc.inspect_xlsx(bytes)
    entries = XlsxBuilder.entries(bytes)
    assert_equal entries.keys, inspection[:entries].map { _1[:name] }
    inspection[:entries].each do |entry|
      compressed, content = entries.fetch(entry[:name])
      assert_equal content.bytesize, entry[:size], entry[:name]
      assert_equal compressed.bytesize, entry[:compressed_size], entry[:name]
    end
    assert_equal [{name: "Input", part: "xl/worksheets/sheet1.xml"}, {name: "Total", part: "xl/worksheets/sheet2.xml"}],
      inspection[:sheets]
    assert_empty inspection[:problems]
  end

  def test_a_sheet_part_with_an_absolute_target
    parts = XlsxBuilder.parts
    parts["xl/_rels/workbook.xml.rels"] = parts["xl/_rels/workbook.xml.rels"].sub('Target="worksheets/sheet2.xml"', 'Target="/xl/worksheets/sheet2.xml"')
    assert_equal "xl/worksheets/sheet2.xml", inspect_parts(parts)[:sheets].last[:part]
  end

  def test_lists_duplicate_and_encrypted_entries
    parts = XlsxBuilder.parts.to_a
    bytes = XlsxBuilder.zip(parts + [parts.last])
    assert_equal ["the zip has duplicate entries"], IronCalc.inspect_xlsx(bytes)[:problems]
    bytes = XlsxBuilder.zip(parts)
    bytes.setbyte(bytes.rindex("PK\x01\x02".b) + 8, 1)
    assert_equal ["the zip has encrypted entries"], IronCalc.inspect_xlsx(bytes)[:problems]
  end

  def test_an_encrypted_workbook_has_no_sheets_to_list
    bytes = XlsxBuilder.zip(XlsxBuilder.parts)
    header = -1
    bytes.setbyte(header + 8, bytes.getbyte(header + 8) | 1) while (header = bytes.index("PK\x01\x02".b, header + 1))
    inspection = IronCalc.inspect_xlsx(bytes)
    assert_equal ["the zip has encrypted entries"], inspection[:problems]
    assert_equal XlsxBuilder.parts.size, inspection[:entries].size
    assert_empty inspection[:sheets]
  end

  INPUT = '<sheet name="Input" sheetId="1" r:id="rId1"/>'

  # The workbook with something else in place of the first sheet, and of its
  # relationship's target.
  def with_sheet(sheet, target: "worksheets/sheet1.xml")
    parts = XlsxBuilder.parts
    parts["xl/workbook.xml"] = parts["xl/workbook.xml"].sub(INPUT, sheet)
    parts["xl/_rels/workbook.xml.rels"] = parts["xl/_rels/workbook.xml.rels"].sub("worksheets/sheet1.xml", target)
    XlsxBuilder.zip(parts)
  end

  # Which attribute counts depends on its namespace, not on its prefix.
  def test_finds_the_sheets_the_engine_loads
    relationships = XlsxBuilder::REL
    {
      '<sheet xmlns:z="urn:z" z:name="Total" z:id="rId2" name="Input" sheetId="1" r:id="rId1"/>' => %w[Input sheet1],
      %(<sheet xmlns:z="#{relationships}" name="Input" sheetId="1" z:id="rId1"/>) => %w[Input sheet1],
      %(<sheet xmlns:z="#{relationships.sub(":", "&#58;")}" name="Input" sheetId="1" z:id="rId1" id="rId2"/>) => %w[Input sheet1],
      '<sheet z:name="Undeclared" name="Input" sheetId="1" r:id="rId1"/>' => %w[Undeclared sheet1]
    }.each do |sheet, (name, part)|
      bytes = with_sheet(sheet)
      assert_equal({name: name, part: "xl/worksheets/#{part}.xml"}, IronCalc.inspect_xlsx(bytes)[:sheets].first, sheet)
      model = IronCalc.load_from_xlsx_bytes(bytes, "x", "en", "UTC", "en")
      assert_equal name, model.get_worksheets_properties.first[:name], sheet
      assert_equal "Code", model.get_cell_value_by_index(0, 1, 1), sheet
    end
  end

  def test_skips_sheets_that_are_not_worksheets
    parts = XlsxBuilder.parts
    parts["xl/_rels/workbook.xml.rels"] = parts["xl/_rels/workbook.xml.rels"].sub('/worksheet" Target="worksheets/sheet1', '/chartsheet" Target="chartsheets/sheet1')
    assert_equal %w[Total], inspect_parts(parts)[:sheets].map { _1[:name] }
  end

  def test_raises_for_a_sheet_without_a_part_of_its_own
    {
      INPUT.sub("rId1", "rId77") => 'sheet "Input" has no relationship "rId77"',
      INPUT.sub(' r:id="rId1"', "") => "a sheet has no name or relationship",
      INPUT.sub("rId1", "rId2") => 'sheet "Total" shares its part with another'
    }.each do |sheet, message|
      error = assert_raises(IronCalc::Error, sheet) { IronCalc.inspect_xlsx(with_sheet(sheet)) }
      assert_equal "xl/workbook.xml: #{message}", error.message
    end
    error = assert_raises(IronCalc::Error) { IronCalc.inspect_xlsx(with_sheet(INPUT, target: "/xl/worksheets/sheet2.xml")) }
    assert_match(/"Total" shares its part/, error.message)
  end

  # Each sheet would get its own copy of the target: gigabytes, from a small zip.
  def test_does_not_repeat_a_long_target_for_every_sheet
    bytes = with_sheet(INPUT * 100_000, target: "a" * 1_000_000)
    assert_match(/shares its part/, assert_raises(IronCalc::Error) { IronCalc.inspect_xlsx(bytes) }.message)
  end

  def test_raises_for_what_is_not_an_xlsx
    assert_match(/not a readable zip/, assert_raises(IronCalc::Error) { IronCalc.inspect_xlsx("not a zip") }.message)
    parts = XlsxBuilder.parts.except("xl/workbook.xml")
    assert_match(%r{xl/workbook.xml}, assert_raises(IronCalc::Error) { inspect_parts(parts) }.message)
  end

  # Only spaces, so the zip is a thousandth of the size.
  def test_refuses_to_unpack_a_huge_workbook
    parts = XlsxBuilder.parts
    parts["xl/workbook.xml"] = parts["xl/workbook.xml"].sub("<sheets>", "#{" " * (32 << 20)}<sheets>")
    assert_equal "xl/workbook.xml is larger than 32 MB", assert_raises(IronCalc::Error) { inspect_parts(parts) }.message
    error = assert_raises(IronCalc::Error) { IronCalc.inspect_xlsx(XlsxBuilder.with_huge_rels(XlsxBuilder.zip(XlsxBuilder.parts))) }
    assert_equal "xl/_rels/workbook.xml.rels is larger than 32 MB", error.message
  end

  # Which makes the declared size an upper limit.
  def test_refuses_an_entry_larger_than_it_declares
    bytes = XlsxBuilder.zip(XlsxBuilder.parts)
    entry = bytes.rindex("xl/workbook.xml".b) - 46
    bytes[entry + 24, 4] = [10].pack("V")
    assert_match(/larger than its declared/, assert_raises(IronCalc::Error) { IronCalc.inspect_xlsx(bytes) }.message)
    assert_match(/larger than its declared/, assert_raises(IronCalc::Error) { IronCalc.load_from_xlsx_bytes(bytes, "x", "en", "UTC", "en") }.message)
  end
end
