module IronCalc
  # A workbook to fill in and read back, that saves into the original xlsx file.
  # Use it for a workbook you didn't make: {Model#to_xlsx_bytes} loses its
  # pictures, charts and data validation, and this keeps them.
  #
  #   patch = IronCalc::XlsxPatch.new(File.binread("in.xlsx"), "en", "UTC", "en")
  #   patch.update_cell_with_number(0, 3, 2, 250)
  #   patch.evaluate
  #   patch.get_cell_value_by_index(0, 10, 2)
  #   File.binwrite("out.xlsx", patch.to_xlsx_bytes)
  #
  # The methods it shares with {Model} work the same.
  class XlsxPatch
    # @param xlsx_bytes [String] the content of an xlsx file
    # @param locale [String]
    # @param tz [String]
    # @param language_id [String]
    # @raise [IronCalc::Error] if it can't be loaded
    def initialize(xlsx_bytes, locale, tz, language_id)
      @xlsx_bytes = xlsx_bytes.dup.freeze
      @model = IronCalc.load_from_xlsx_bytes(@xlsx_bytes, "", locale, tz, language_id)
      @model.evaluate
      @changes = {}
    end

    # @return [void]
    def update_cell_with_number(sheet, row, column, value)
      @model.update_cell_with_number(sheet, row, column, value)
      @changes[[sheet, row, column]] = value
      nil
    end

    # @return [void]
    def update_cell_with_text(sheet, row, column, value)
      @model.update_cell_with_text(sheet, row, column, value)
      @changes[[sheet, row, column]] = value
      nil
    end

    # @return [void]
    def update_cell_with_bool(sheet, row, column, value)
      @model.update_cell_with_bool(sheet, row, column, value)
      @changes[[sheet, row, column]] = value
      nil
    end

    # @param range [Hash] with +:sheet+, +:row+, +:column+, +:width+ and +:height+
    # @return [void]
    def range_clear_contents(range)
      filled = filled_cells(**range)
      @model.range_clear_contents(range)
      filled.each { |cell| @changes[cell] = nil }
      nil
    end

    # Every reason why the changes can't be saved, such as
    # +"Sheet1: C2 holds a formula"+.
    #
    # @return [Array<String>] empty if they can be saved
    def check = IronCalc.check_xlsx_values(@xlsx_bytes, changed_cells)

    # The original file with the changes in it, as {IronCalc.write_xlsx_values}
    # writes them.
    #
    # @return [String] the content of the xlsx file
    # @raise [IronCalc::Error] with the first problem that {#check} finds
    def to_xlsx_bytes = IronCalc.write_xlsx_values(@xlsx_bytes, changed_cells)

    # @return [void]
    def evaluate = @model.evaluate

    # @return [nil, String, Float, Boolean]
    def get_cell_value_by_index(sheet, row, column) = @model.get_cell_value_by_index(sheet, row, column)

    # @return [String]
    def get_formatted_cell_value(sheet, row, column) = @model.get_formatted_cell_value(sheet, row, column)

    # @return [Symbol]
    def get_cell_type(sheet, row, column) = @model.get_cell_type(sheet, row, column)

    # @return [String, nil]
    def get_cell_formula(sheet, row, column) = @model.get_cell_formula(sheet, row, column)

    # @return [Hash]
    def get_style_for_cell(sheet, row, column) = @model.get_style_for_cell(sheet, row, column)

    # @return [Array<Hash>]
    def get_all_cells = @model.get_all_cells

    # @return [Array<Hash>]
    def get_worksheets_properties = @model.get_worksheets_properties

    # @return [Array(Integer, Integer, Integer, Integer)]
    def get_sheet_dimensions(sheet) = @model.get_sheet_dimensions(sheet)

    # @return [Integer]
    def get_frozen_rows_count(sheet) = @model.get_frozen_rows_count(sheet)

    # @return [Integer]
    def get_frozen_columns_count(sheet) = @model.get_frozen_columns_count(sheet)

    # @return [Array<Hash>]
    def get_defined_name_list = @model.get_defined_name_list

    # @return [Array<Hash>]
    def defined_names = @model.defined_names

    private

    def changed_cells
      @changes.map { |(sheet, row, column), value| {sheet:, row:, column:, value:} }
    end

    # Empty cells are left alone, as the range can hold ones that can't be
    # written to, such as those inside a merged range.
    def filled_cells(sheet:, row:, column:, width:, height:)
      cells = @model.get_all_cells.map { |cell| cell.values_at(:index, :row, :column) }
      cells.select do |cell|
        cell[0] == sheet && (row...row + height).cover?(cell[1]) && (column...column + width).cover?(cell[2]) &&
          (@model.get_cell_formula(*cell) || !@model.get_cell_value_by_index(*cell).nil?)
      end
    end
  end
end
