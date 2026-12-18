require "minitest/autorun"
require "ironcalc"
require_relative "fixtures_helper"
require_relative "xlsx_builder"

class XlsxPatchTest < Minitest::Test
  INPUT = 0
  TOTAL = 1
  SHEET1 = "xl/worksheets/sheet1.xml".freeze
  SHEET2 = "xl/worksheets/sheet2.xml".freeze

  def workbook(descriptors: false, comment: "", **parts)
    XlsxBuilder.zip(XlsxBuilder.parts(**parts), descriptors: descriptors, comment: comment)
  end

  def patch_of(bytes = workbook)
    IronCalc::XlsxPatch.new(bytes, "en", "UTC", "en")
  end

  def reload(bytes)
    IronCalc.load_from_xlsx_bytes(bytes, "out", "en", "UTC", "en")
  end

  def part(bytes, name)
    XlsxBuilder.entries(bytes).fetch(name)[1]
  end

  def cell(xml, ref)
    xml[%r{<c r="#{ref}"[^>]*?(?:/>|>.*?</c>)}m]
  end

  def without_cells(xml, refs)
    refs.reduce(xml) { |x, ref| x.sub(%r{<c r="#{ref}"[^>]*?(?:/>|>.*?</c>)}m, "") }
  end

  # --- Reading ---------------------------------------------------------------

  def test_reads_like_a_model
    patch = patch_of
    assert_equal %w[Input Total], patch.get_worksheets_properties.map { _1[:name] }
    assert_equal 10.0, patch.get_cell_value_by_index(INPUT, 2, 2)
    assert_equal "high", patch.get_cell_value_by_index(INPUT, 2, 1)
    assert_equal "Note", patch.get_cell_value_by_index(INPUT, 1, 5)
    assert_equal :number, patch.get_cell_type(INPUT, 2, 2)
    assert_equal "=IF(A2=\"high\",B2*0.21,B2*0.09)", patch.get_cell_formula(INPUT, 2, 3)
    assert_equal "mm-dd-yy", patch.get_style_for_cell(INPUT, 2, 4)[:num_fmt]
    assert_equal "01-01-26", patch.get_formatted_cell_value(INPUT, 2, 4)
    assert_equal 1, patch.get_frozen_rows_count(INPUT)
    assert_equal 0, patch.get_frozen_columns_count(INPUT)
    assert_equal [1, 10, 1, 8], patch.get_sheet_dimensions(INPUT)
    assert_includes patch.get_all_cells, {index: TOTAL, row: 1, column: 1}
    assert_equal({name: "lstCode", scope: nil, formula: "Input!$A$2:$A$10"}, patch.defined_names.find { _1[:name] == "lstCode" })
    assert_equal patch.get_defined_name_list, patch.defined_names
  end

  def test_offers_only_the_subset
    %i[set_user_input update_cell_with_formula set_cell_style range_clear_all insert_rows
      new_sheet delete_sheet new_defined_name copy_cell_style save_to_xlsx to_bytes].each do |name|
      refute_respond_to patch_of, name
    end
  end

  def test_refuses_what_it_cannot_patch_at_once
    assert_raises(IronCalc::Error) { patch_of("not a zip") }
    patch = patch_of
    assert_raises(IronCalc::Error) { patch.update_cell_with_number(5, 1, 1, 1) }
    assert_raises(IronCalc::Error) { patch.update_cell_with_number(INPUT, 0, 1, 1) }
    assert_raises(IronCalc::Error) { patch.update_cell_with_number(INPUT, 1, 16_385, 1) }
    assert_raises(IronCalc::Error) { patch.update_cell_with_number(INPUT, 3, 2, Float::NAN) }
    assert_raises(IronCalc::Error) { patch.update_cell_with_number(INPUT, 3, 2, Float::INFINITY) }
    assert_empty patch.check
  end

  # --- The line --------------------------------------------------------------

  def edit(patch)
    patch.update_cell_with_text(INPUT, 3, 1, "low")
    patch.update_cell_with_number(INPUT, 3, 2, 250)
    patch.update_cell_with_text(INPUT, 4, 1, "R&D <test> \"q\"\r")
    patch.update_cell_with_number(INPUT, 4, 2, 12.75)
    patch.update_cell_with_number(INPUT, 4, 4, 46082)
    patch.range_clear_contents({sheet: INPUT, row: 2, column: 2, width: 1, height: 1})
    patch.update_cell_with_bool(TOTAL, 12, 3, true)
    patch.update_cell_with_text(TOTAL, 2, 5, "  padded ")
    patch
  end

  def test_writes_values_as_the_table_says
    out = edit(patch_of).to_xlsx_bytes
    sheet1 = part(out, SHEET1)
    assert_equal '<c r="A3" s="1" t="inlineStr"><is><t>low</t></is></c>', cell(sheet1, "A3")
    assert_equal '<c r="B3" s="1"><v>250</v></c>', cell(sheet1, "B3")
    assert_equal '<c r="A4" s="1" t="inlineStr"><is><t xml:space="preserve">R&amp;D &lt;test&gt; &quot;q&quot;&#13;</t></is></c>', cell(sheet1, "A4")
    assert_equal '<c r="B4" s="1"><v>12.75</v></c>', cell(sheet1, "B4")
    assert_equal '<c r="D4" s="2"><v>46082</v></c>', cell(sheet1, "D4")
    assert_equal '<c r="B2" s="1"/>', cell(sheet1, "B2")
    sheet2 = part(out, SHEET2)
    assert_includes sheet2, '<row r="12" spans="3:3"><c r="C12" t="b"><v>1</v></c></row></sheetData>'
    assert_includes sheet2, '<c r="E2" t="inlineStr"><is><t xml:space="preserve">  padded </t></is></c></row>'
    assert_includes sheet2, '<dimension ref="A1:E12"/>'

    model = reload(out)
    assert_equal "low", model.get_cell_value_by_index(INPUT, 3, 1)
    assert_equal 250.0, model.get_cell_value_by_index(INPUT, 3, 2)
    assert_equal "R&D <test> \"q\"\r", model.get_cell_value_by_index(INPUT, 4, 1)
    assert_nil model.get_cell_value_by_index(INPUT, 2, 2)
    assert_equal true, model.get_cell_value_by_index(TOTAL, 12, 3)
    assert_equal "  padded ", model.get_cell_value_by_index(TOTAL, 2, 5)
    assert model.get_style_for_cell(INPUT, 2, 2)[:fill].to_s.include?("FFFF99"), "B2 keeps its style"
  end

  def test_a_new_cell_takes_the_column_style
    patch = patch_of
    patch.update_cell_with_number(INPUT, 5, 6, 3.5)
    out = patch.to_xlsx_bytes
    assert_equal '<c r="F5" s="3"><v>3.5</v></c>', cell(part(out, SHEET1), "F5")
    assert_includes part(out, SHEET1), '<row r="5" spans="1:6">'
  end

  def test_text_that_looks_like_a_number_or_formula_stays_text
    before = workbook
    patch = patch_of(before)
    patch.update_cell_with_text(INPUT, 5, 1, "123")
    patch.update_cell_with_text(INPUT, 6, 1, "=1+1")
    refute_equal patch.get_style_for_cell(INPUT, 2, 1), patch.get_style_for_cell(INPUT, 5, 1), "the engine adds a quote prefix"
    out = patch.to_xlsx_bytes
    assert_equal '<c r="A5" s="1" t="inlineStr"><is><t>123</t></is></c>', cell(part(out, SHEET1), "A5")
    model = reload(out)
    assert_equal "123", model.get_cell_value_by_index(INPUT, 5, 1)
    assert_equal :text, model.get_cell_type(INPUT, 5, 1)
    assert_equal "=1+1", model.get_cell_value_by_index(INPUT, 6, 1)
    assert_equal XlsxBuilder.entries(before)["xl/styles.xml"], XlsxBuilder.entries(out)["xl/styles.xml"]
  end

  def test_writing_the_current_value_back_changes_nothing
    before = workbook
    patch = patch_of(before)
    patch.update_cell_with_number(INPUT, 2, 2, 10)
    patch.update_cell_with_text(INPUT, 2, 1, "high")
    patch.range_clear_contents({sheet: INPUT, row: 3, column: 1, width: 2, height: 5})
    patch.update_cell_with_number(INPUT, 7, 2, 1)
    patch.range_clear_contents({sheet: INPUT, row: 7, column: 2, width: 1, height: 1})
    assert_empty patch.check
    assert_equal before, patch.to_xlsx_bytes
  end

  def refusals(bytes = workbook)
    patch = patch_of(bytes)
    yield patch
    reasons = patch.check
    error = assert_raises(IronCalc::XlsxPatch::Refused) { patch.to_xlsx_bytes }
    assert_kind_of IronCalc::Error, error
    assert_equal reasons, error.reasons
    assert_includes error.message, error.reasons.first
    reasons
  end

  def test_refuses_a_formula_cell
    assert_equal ["Total!A1 holds a formula"], refusals { _1.update_cell_with_number(TOTAL, 1, 1, 1) }
    assert_equal ["Total!B1 holds a formula"],
      refusals { _1.range_clear_contents({sheet: TOTAL, row: 1, column: 2, width: 1, height: 1}) }
  end

  def test_refuses_locked_cells_on_a_protected_sheet
    assert_equal ["Input!A1 is locked on a protected sheet"], refusals { _1.update_cell_with_text(INPUT, 1, 1, "x") }
    assert_equal ["Input!E2 is locked on a protected sheet"], refusals { _1.update_cell_with_number(INPUT, 2, 5, 1) }
    patch = patch_of(workbook(protection: ""))
    patch.update_cell_with_text(INPUT, 1, 1, "x")
    assert_empty patch.check
  end

  def test_refuses_a_covered_cell_of_a_merged_range
    assert_equal ["Input!H1 is inside the merged range G1:H1"], refusals { _1.update_cell_with_number(INPUT, 1, 8, 1) }
    patch = patch_of
    patch.update_cell_with_number(INPUT, 1, 7, 6)
    assert_empty patch.check
  end

  def test_a_write_the_engine_refuses_leaves_no_change
    patch = patch_of
    assert_raises(IronCalc::Error) { patch.range_clear_contents({sheet: TOTAL, row: 3, column: 3, width: 1, height: 1}) }
    assert_empty patch.check
    assert_equal workbook, patch.to_xlsx_bytes
  end

  def test_refuses_a_cell_inside_an_array_formula
    assert_includes refusals { _1.update_cell_with_number(TOTAL, 3, 3, 1) },
      "Total!C3 is inside the array formula range C2:C3"
  end

  def test_refuses_cell_metadata
    rows = XlsxBuilder.input_rows_xml.sub('<c r="B5" s="1"/>', '<c r="B5" s="1" vm="1"><v>0</v></c>')
    assert_equal ["Input!B5 carries cell metadata (cm/vm)"],
      refusals(workbook(input_rows: rows)) { _1.update_cell_with_number(INPUT, 5, 2, 4) }
  end

  def test_refuses_text_xlsx_cannot_hold
    assert_equal ["Input!A3: text longer than 32,767 characters"],
      refusals { _1.update_cell_with_text(INPUT, 3, 1, "x" * 32_768) }
    assert_equal ["Input!A3: text with characters xlsx can't hold"],
      refusals { _1.update_cell_with_text(INPUT, 3, 1, "bell\a") }
  end

  def test_lists_every_reason
    reasons = refusals do |patch|
      patch.update_cell_with_number(INPUT, 2, 3, 1)
      patch.update_cell_with_text(INPUT, 1, 1, "x")
    end
    assert_equal ["Input!A1 is locked on a protected sheet", "Input!C2 holds a formula",
      "Input!C2 is locked on a protected sheet"], reasons
  end

  # --- Bytes -------------------------------------------------------------------

  def test_untouched_records_are_byte_identical
    [false, true].each do |descriptors|
      before = workbook(descriptors: descriptors, comment: "kept")
      out = edit(patch_of(before)).to_xlsx_bytes
      a = XlsxBuilder.entries(before)
      b = XlsxBuilder.entries(out)
      assert_equal a.keys, b.keys
      (a.keys - [SHEET1, SHEET2, "xl/workbook.xml"]).each do |name|
        assert_equal a[name][0], b[name][0], "#{name} is copied byte for byte"
      end
      assert_equal a["xl/workbook.xml"][1].sub(/<calcPr[^>]*>/, ""), b["xl/workbook.xml"][1].sub(/<calcPr[^>]*>/, "")
      written = %w[A3 B3 A4 B4 D4 B2 C2 C3 C4]
      assert_equal without_cells(a[SHEET1][1], written), without_cells(b[SHEET1][1], written)
      assert out.end_with?("kept"), "the archive comment is kept"
      assert_equal "low", reload(out).get_cell_value_by_index(INPUT, 3, 1)
    end
  end

  def test_full_calc_on_load_already_set_leaves_the_workbook_part_alone
    before = workbook(calc_pr: '<calcPr calcId="1" fullCalcOnLoad="1"/>')
    out = edit(patch_of(before)).to_xlsx_bytes
    assert_equal XlsxBuilder.entries(before)["xl/workbook.xml"][0], XlsxBuilder.entries(out)["xl/workbook.xml"][0]
  end

  def test_full_calc_on_load_is_added_without_a_calc_pr
    out = edit(patch_of(workbook(calc_pr: ""))).to_xlsx_bytes
    assert_includes part(out, "xl/workbook.xml"), '<calcPr fullCalcOnLoad="1"/></workbook>'
  end

  def test_a_self_closing_row_and_sheet_data
    parts = XlsxBuilder.parts
    parts[SHEET2] = parts[SHEET2].sub(%r{<sheetData>.*</sheetData>}m, "<sheetData/>")
    patch = patch_of(XlsxBuilder.zip(parts))
    patch.update_cell_with_number(TOTAL, 4, 2, 7)
    assert_includes part(patch.to_xlsx_bytes, SHEET2), '<sheetData><row r="4" spans="2:2"><c r="B4"><v>7</v></c></row></sheetData>'

    rows = XlsxBuilder.input_rows_xml.sub(%r{<row r="6".*?</row>}, '<row r="6" ht="20" customHeight="1"/>')
    patch = patch_of(workbook(input_rows: rows, protection: ""))
    patch.update_cell_with_number(INPUT, 6, 2, 7)
    assert_includes part(patch.to_xlsx_bytes, SHEET1), '<row r="6" ht="20" customHeight="1"><c r="B6"><v>7</v></c></row>'
  end

  # --- Other producers ------------------------------------------------------------

  def test_the_engines_own_xlsx
    model = IronCalc.create("m", "en", "UTC", "en")
    model.set_user_input(0, 1, 1, "3")
    model.set_user_input(0, 2, 1, "=A1*2")
    model.evaluate
    patch = patch_of(model.to_xlsx_bytes)
    patch.update_cell_with_number(0, 1, 1, 5)
    assert_empty patch.check
    out = reload(patch.to_xlsx_bytes)
    assert_equal 5.0, out.get_cell_value_by_index(0, 1, 1)
    out.evaluate
    assert_equal 10.0, out.get_cell_value_by_index(0, 2, 1)
  end

  # Each engine fixture is a real Excel-saved file: change one value and reload.
  FixturesHelper.calc_test_files.each do |path|
    name = File.basename(path, ".xlsx")
    define_method("test_calc_fixture_#{name.gsub(/[^0-9A-Za-z]/, "_")}") do
      bytes = File.binread(path)
      cells = patch_of(bytes).then do |patch|
        patch.get_all_cells.map { _1.values_at(:index, :row, :column) }.select do |at|
          !patch.get_cell_formula(*at) && %i[number text].include?(patch.get_cell_type(*at))
        end
      end
      edits = cells.lazy.map do |at|
        patch = patch_of(bytes)
        value = patch.get_cell_value_by_index(*at)
        new_value = value.is_a?(String) ? "#{value}x" : value + 1
        value.is_a?(String) ? patch.update_cell_with_text(*at, new_value) : patch.update_cell_with_number(*at, new_value)
        [patch, at, new_value, patch.check]
      end
      # The first value cell outside an array formula's range.
      edit = edits.find { |*, refusals| refusals.none? { _1.include?("inside the array formula range") } }
      skip "#{name}: no value cell outside an array formula" unless edit
      patch, at, new_value, refusals = edit
      assert_empty refusals
      assert_equal new_value, reload(patch.to_xlsx_bytes).get_cell_value_by_index(*at)
    end
  end
end
