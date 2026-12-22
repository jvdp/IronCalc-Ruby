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

  def test_lists_the_settings_ironcalc_ignores
    parts = XlsxBuilder.parts(calc_pr: '<calcPr calcId="1" fullPrecision="0"/>')
    parts["xl/workbook.xml"] = parts["xl/workbook.xml"].sub("<workbookPr/>", '<workbookPr date1904="1"/>')
    assert_equal ["the workbook uses 1904 dates", "the workbook uses precision as displayed"], inspect_parts(parts)[:problems]
  end

  def test_lists_duplicate_and_encrypted_entries
    parts = XlsxBuilder.parts.to_a
    bytes = XlsxBuilder.zip(parts + [parts.last])
    assert_equal ["the zip has duplicate entries"], IronCalc.inspect_xlsx(bytes)[:problems]
    bytes = XlsxBuilder.zip(parts)
    bytes.setbyte(bytes.rindex("PK\x01\x02".b) + 8, 1)
    assert_equal ["the zip has encrypted entries"], IronCalc.inspect_xlsx(bytes)[:problems]
  end

  def test_raises_for_what_is_not_an_xlsx
    assert_match(/not a readable zip/, assert_raises(IronCalc::Error) { IronCalc.inspect_xlsx("not a zip") }.message)
    parts = XlsxBuilder.parts.except("xl/workbook.xml")
    assert_match(%r{xl/workbook.xml}, assert_raises(IronCalc::Error) { inspect_parts(parts) }.message)
  end

  # The zip declares an inflated size of 2^62, which must not be allocated.
  def test_a_declared_size_is_not_believed
    inspection = IronCalc.inspect_xlsx(XlsxBuilder.with_huge_rels(XlsxBuilder.zip(XlsxBuilder.parts)))
    assert_equal 2**62, inspection[:entries].find { _1[:name] == "xl/_rels/workbook.xml.rels" }[:size]
    assert_equal 2, inspection[:sheets].size
  end
end
