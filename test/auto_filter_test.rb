require "minitest/autorun"
require "ironcalc"
require_relative "models_helper"
require_relative "xlsx_builder"

# The autofilter of a sheet on both APIs, read from files that have one on their
# first sheet: the engine's setters aren't exposed.
class AutoFilterTest < Minitest::Test
  include ModelsHelper

  CRITERIA = '<autoFilter ref="A1:D10"><filterColumn colId="0"><filters blank="1"><filter val="high"/></filters></filterColumn>' \
    '<filterColumn colId="1"><customFilters and="1"><customFilter operator="greaterThan" val="5"/>' \
    '<customFilter operator="notEqual" val="x*"/></customFilters></filterColumn>' \
    '<sortState ref="A2:D10"><sortCondition descending="1" ref="B2:B10"/></sortState></autoFilter>'

  def load(bytes) = IronCalc.load_from_xlsx_bytes(bytes, "m", LOCALE, TIMEZONE, LANGUAGE)

  def load_user_model(bytes) = IronCalc.create_user_model_from_xlsx_bytes(bytes, "m", LOCALE, TIMEZONE, LANGUAGE)

  # The sheet has the filter `xml`, and the workbook the hidden name for it.
  def xlsx(xml)
    parts = XlsxBuilder.parts
    parts["xl/worksheets/sheet1.xml"] = parts["xl/worksheets/sheet1.xml"].sub('<autoFilter ref="A1:D10"/>', xml)
    XlsxBuilder.zip(parts)
  end

  def test_range
    bytes = XlsxBuilder.zip(XlsxBuilder.parts)
    [load(bytes), load_user_model(bytes)].each do |model|
      assert_equal({range: "A1:D10", sort: nil, columns: []}, model.get_auto_filter(0))
      assert_nil model.get_auto_filter(1)
      assert_equal ["lstCode"], model.defined_names.map { |n| n[:name] }
    end
  end

  def test_criteria
    bytes = xlsx(CRITERIA)
    [load(bytes), load_user_model(bytes)].each do |model|
      assert_equal({
        range: "A1:D10",
        sort: {column: 1, descending: true},
        columns: [
          {column: 0, filter: {type: "Values", values: ["high"], blanks: true}},
          {column: 1, filter: {type: "Custom", and: true, conditions: [
            {type: "NumberGreaterThan", value: 5.0}, {type: "TextNotEquals", value: "x*"}
          ]}}
        ]
      }, model.get_auto_filter(0))
    end
  end

  def test_round_trips
    model = load(xlsx(CRITERIA))

    assert_equal model.get_auto_filter(0), load(model.to_xlsx_bytes).get_auto_filter(0)
    assert_equal model.get_auto_filter(0), IronCalc.load_from_bytes(model.to_bytes, LANGUAGE).get_auto_filter(0)
  end

  def test_no_filter
    assert_nil model.get_auto_filter(0)
    assert_nil user_model.get_auto_filter(0)
  end

  def test_unknown_sheet_raises
    assert_raises(IronCalc::Error) { model.get_auto_filter(9) }
    assert_raises(IronCalc::Error) { user_model.get_auto_filter(9) }
  end
end
