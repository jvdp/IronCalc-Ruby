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
