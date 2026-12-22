require "minitest/autorun"
require "ironcalc"
require_relative "fixtures_helper"
require_relative "xlsx_builder"

class InspectXlsxTest < Minitest::Test
  def inspect_parts(parts = XlsxBuilder.parts)
    IronCalc.inspect_xlsx(XlsxBuilder.zip(parts))
  end

  # The sheets can't be read, and the problems say why. The rest is reported.
  def assert_unreadable(problem, bytes)
    inspection = IronCalc.inspect_xlsx(bytes)
    assert_equal [problem], inspection[:problems]
    assert_empty inspection[:sheets]
    refute_empty inspection[:files]
  end

  def test_lists_the_files_and_the_sheets
    bytes = XlsxBuilder.zip(XlsxBuilder.parts)
    inspection = IronCalc.inspect_xlsx(bytes)
    entries = XlsxBuilder.entries(bytes)
    assert_equal entries.keys, inspection[:files].map { _1[:name] }
    inspection[:files].each do |file|
      compressed, content = entries.fetch(file[:name])
      assert_equal content.bytesize, file[:size], file[:name]
      assert_equal compressed.bytesize, file[:compressed_size], file[:name]
    end
    assert_equal [{name: "Input", file: "xl/worksheets/sheet1.xml"}, {name: "Total", file: "xl/worksheets/sheet2.xml"}],
      inspection[:sheets]
    assert_empty inspection[:problems]
  end

  def test_finds_the_sheets_the_engine_loads_from_its_own_test_workbooks
    dir = FixturesHelper.dir or skip "engine fixtures not available"
    paths = Dir[File.join(dir, "**", "*.xlsx")]
    refute_empty paths
    paths.each do |path|
      bytes = File.binread(path)
      inspection = IronCalc.inspect_xlsx(bytes)
      sheets = IronCalc.load_from_xlsx_bytes(bytes, "x", "en", "UTC", "en").get_worksheets_properties
      assert_equal sheets.map { _1[:name] }, inspection[:sheets].map { _1[:name] }, path
      assert_empty inspection[:sheets].map { _1[:file] } - inspection[:files].map { _1[:name] }, path
      assert_empty inspection[:problems], path
    end
  end

  def test_a_sheet_file_with_an_absolute_target
    parts = XlsxBuilder.parts
    parts["xl/_rels/workbook.xml.rels"] = parts["xl/_rels/workbook.xml.rels"].sub('Target="worksheets/sheet2.xml"', 'Target="/xl/worksheets/sheet2.xml"')
    assert_equal "xl/worksheets/sheet2.xml", inspect_parts(parts)[:sheets].last[:file]
  end

  def test_lists_duplicate_and_encrypted_files
    parts = XlsxBuilder.parts.to_a
    bytes = XlsxBuilder.zip(parts + [parts.last])
    assert_equal ["the zip has duplicate files"], IronCalc.inspect_xlsx(bytes)[:problems]
    bytes = XlsxBuilder.zip(parts)
    bytes.setbyte(bytes.rindex("PK\x01\x02".b) + 8, 1)
    assert_equal ["the zip has encrypted files"], IronCalc.inspect_xlsx(bytes)[:problems]
  end

  def test_an_encrypted_workbook_has_no_sheets_to_list
    bytes = XlsxBuilder.zip(XlsxBuilder.parts)
    header = -1
    bytes.setbyte(header + 8, bytes.getbyte(header + 8) | 1) while (header = bytes.index("PK\x01\x02".b, header + 1))
    inspection = IronCalc.inspect_xlsx(bytes)
    assert_equal ["the zip has encrypted files", "xl/_rels/workbook.xml.rels: unsupported Zip archive: Password required to decrypt file"], inspection[:problems]
    assert_equal XlsxBuilder.parts.size, inspection[:files].size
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

  def test_the_relationships_can_have_another_prefix
    bytes = with_sheet(%(<sheet xmlns:z="#{XlsxBuilder::REL}" name="Input" sheetId="1" z:id="rId1"/>))
    assert_equal({name: "Input", file: "xl/worksheets/sheet1.xml"}, IronCalc.inspect_xlsx(bytes)[:sheets].first)
  end

  # The engine picks one by its namespace, which could be the other one.
  def test_a_sheet_with_two_names_or_relationships
    {
      '<sheet xmlns:z="urn:z" z:id="rId2" name="Input" sheetId="1" r:id="rId1"/>' => "@id",
      '<sheet name="Input" sheetId="1" r:id="rId1" id="rId2"/>' => "@id",
      '<sheet xmlns:z="urn:z" z:name="Total" name="Input" sheetId="1" r:id="rId1"/>' => "@name"
    }.each do |sheet, field|
      assert_unreadable "xl/workbook.xml: duplicate field `#{field}`", with_sheet(sheet)
    end
  end

  def test_skips_sheets_that_are_not_worksheets
    parts = XlsxBuilder.parts
    parts["xl/_rels/workbook.xml.rels"] = parts["xl/_rels/workbook.xml.rels"].sub('/worksheet" Target="worksheets/sheet1', '/chartsheet" Target="chartsheets/sheet1')
    assert_equal %w[Total], inspect_parts(parts)[:sheets].map { _1[:name] }
  end

  def test_a_sheet_without_a_file_of_its_own
    {
      INPUT.sub("rId1", "rId77") => 'sheet "Input" has no relationship "rId77"',
      INPUT.sub(' r:id="rId1"', "") => "xl/workbook.xml: missing field `@id`",
      INPUT.sub("rId1", "rId2") => 'sheet "Total" shares its file with another'
    }.each { |sheet, problem| assert_unreadable problem, with_sheet(sheet) }
    assert_unreadable 'sheet "Total" shares its file with another', with_sheet(INPUT, target: "/xl/worksheets/sheet2.xml")
  end

  # Each sheet would get its own copy of the target: gigabytes, from a small zip.
  def test_does_not_repeat_a_long_target_for_every_sheet
    bytes = with_sheet(INPUT * 100_000, target: "a" * 1_000_000)
    assert_unreadable 'sheet "Input" shares its file with another', bytes
  end

  def test_what_is_not_an_xlsx
    assert_match(/not a readable zip/, assert_raises(IronCalc::Error) { IronCalc.inspect_xlsx("not a zip") }.message)
    assert_unreadable "xl/workbook.xml: specified file not found in archive", XlsxBuilder.zip(XlsxBuilder.parts.except("xl/workbook.xml"))
  end

  def test_a_byte_order_mark
    parts = XlsxBuilder.parts
    %w[xl/workbook.xml xl/_rels/workbook.xml.rels].each { parts[_1] = "\uFEFF#{parts[_1]}" }
    assert_equal inspect_parts[:sheets], inspect_parts(parts)[:sheets]
  end

  # Only spaces, so the zip is a thousandth of the size.
  def test_does_not_unpack_a_huge_workbook
    parts = XlsxBuilder.parts
    parts["xl/workbook.xml"] = parts["xl/workbook.xml"].sub("<sheets>", "#{" " * (32 << 20)}<sheets>")
    assert_unreadable "xl/workbook.xml is larger than 32 MB", XlsxBuilder.zip(parts)
    assert_unreadable "xl/_rels/workbook.xml.rels is larger than 32 MB", XlsxBuilder.with_huge_rels(XlsxBuilder.zip(XlsxBuilder.parts))
  end

  # Which makes the declared size an upper limit.
  def test_does_not_read_a_file_past_its_declared_size
    bytes = XlsxBuilder.zip(XlsxBuilder.parts)
    entry = bytes.rindex("xl/workbook.xml".b) - 46
    bytes[entry + 24, 4] = [10].pack("V")
    assert_match(/larger than its declared/, IronCalc.inspect_xlsx(bytes)[:problems].first)
    assert_match(/larger than its declared/, assert_raises(IronCalc::Error) { IronCalc.load_from_xlsx_bytes(bytes, "x", "en", "UTC", "en") }.message)
  end
end
