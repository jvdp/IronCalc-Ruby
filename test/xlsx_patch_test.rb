require "minitest/autorun"
require "ironcalc"
require_relative "xlsx_builder"

class XlsxPatchTest < Minitest::Test
  INPUT = 0
  TOTAL = 1

  def setup
    @bytes = XlsxBuilder.zip(XlsxBuilder.parts)
    @patch = IronCalc::XlsxPatch.new(@bytes, "en", "UTC", "en")
  end

  def load(bytes) = IronCalc.load_from_xlsx_bytes(bytes, "", "en", "UTC", "en")

  def saved = load(@patch.to_xlsx_bytes)

  def area(sheet, row, column, width, height)
    {sheet:, row:, column:, width:, height:}
  end

  def test_reads_like_a_model
    model = load(@bytes).tap(&:evaluate)
    readers = IronCalc::XlsxPatch.public_instance_methods(false).grep(/\Aget_|defined_names/)
    readers.each do |name|
      arguments = [INPUT, 2, 3].first(model.method(name).arity)
      assert_equal model.public_send(name, *arguments), @patch.public_send(name, *arguments), name
    end
  end

  def test_saves_each_kind_of_change
    @patch.update_cell_with_number(INPUT, 3, 2, 250)
    @patch.update_cell_with_text(INPUT, 3, 1, "123")
    @patch.update_cell_with_bool(TOTAL, 12, 3, true)
    @patch.range_clear_contents(area(INPUT, 2, 2, 1, 1))
    model = saved
    assert_equal 250.0, model.get_cell_value_by_index(INPUT, 3, 2)
    assert_equal "123", model.get_cell_value_by_index(INPUT, 3, 1)
    assert_equal true, model.get_cell_value_by_index(TOTAL, 12, 3)
    assert_nil model.get_cell_value_by_index(INPUT, 2, 2)
  end

  def test_formulas_use_the_changes_after_evaluate
    @patch.update_cell_with_number(INPUT, 2, 2, 1000)
    @patch.evaluate
    assert_in_delta 210, @patch.get_cell_value_by_index(INPUT, 2, 3)
  end

  def test_a_cleared_change_is_not_saved
    @patch.update_cell_with_number(TOTAL, 12, 3, 5)
    @patch.range_clear_contents(area(TOTAL, 12, 3, 1, 1))
    assert_nil saved.get_cell_value_by_index(TOTAL, 12, 3)
  end

  # G1:H1 is a merged range, and the rest of the columns is empty.
  def test_clears_only_the_filled_cells
    @patch.update_cell_with_number(INPUT, 1, 7, 6)
    @patch.range_clear_contents(area(INPUT, 1, 7, 2, 1_048_576))
    assert_nil saved.get_cell_value_by_index(INPUT, 1, 7)
  end

  def test_check_lists_what_can_not_be_saved
    @patch.update_cell_with_number(INPUT, 3, 2, 250)
    assert_empty @patch.check
    @patch.update_cell_with_number(TOTAL, 3, 3, 1)
    @patch.update_cell_with_number(INPUT, 2, 3, 1)
    @patch.update_cell_with_text(INPUT, 3, 1, "x" * 32_768)
    problems = ["Input: C2 holds a formula", "Input: A3 can't hold more than 32767 characters", "Total: C3 is inside an array formula's range"]
    assert_equal problems, @patch.check
    assert_equal problems.first, assert_raises(IronCalc::Error) { @patch.to_xlsx_bytes }.message
  end

  def test_a_failed_change_is_not_saved
    assert_raises(IronCalc::Error) { @patch.update_cell_with_number(9, 1, 1, 1) }
    assert_equal IronCalc.write_xlsx_values(@bytes, []), @patch.to_xlsx_bytes
  end
end
