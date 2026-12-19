require "minitest/autorun"
require "ironcalc"
require "open3"
require "timeout"
require "tmpdir"

# Loading runs without Ruby's global lock.
class LoadThreadsTest < Minitest::Test
  ROWS = 20_000
  SETTINGS = ["en", "UTC", "en"].freeze

  def self.source
    @source ||= IronCalc.create("big", *SETTINGS).tap do |model|
      (1..ROWS).each do |row|
        model.update_cell_with_number(0, row, 1, row)
        model.update_cell_with_text(0, row, 2, "text #{row}")
        model.update_cell_with_formula(0, row, 3, "=A#{row}*2+SUM(A#{row}:A#{row + 3})")
      end
      model.evaluate
    end
  end

  def self.xlsx = @xlsx ||= source.to_xlsx_bytes

  def now = Process.clock_gettime(Process::CLOCK_MONOTONIC)

  def load_xlsx = IronCalc.load_from_xlsx_bytes(self.class.xlsx, "big", *SETTINGS)

  # How often another thread runs while the block does, away from its edges.
  def ticks_during
    ticks = Queue.new
    ticker = Thread.new do
      loop do
        ticks << now
        sleep 0.002
      end
    end
    ticks.pop
    start = now
    yield
    finish = now
    Array.new(ticks.size) { ticks.pop }.count { _1.between?(start + 0.01, finish - 0.01) }
  ensure
    ticker.kill.join
  end

  def assert_lets_threads_run(name, &load)
    assert_operator ticks_during(&load), :>=, 3, "#{name} held the lock"
  end

  def test_other_threads_run_during_a_load_from_memory
    xlsx = self.class.xlsx
    assert_lets_threads_run("load_from_xlsx_bytes") { load_xlsx }
    assert_lets_threads_run("create_user_model_from_xlsx_bytes") { IronCalc.create_user_model_from_xlsx_bytes(xlsx, "big", *SETTINGS) }
  end

  def test_other_threads_run_during_a_load_from_a_file
    Dir.mktmpdir do |dir|
      xlsx = File.join(dir, "big.xlsx")
      File.binwrite(xlsx, self.class.xlsx)
      assert_lets_threads_run("load_from_xlsx") { IronCalc.load_from_xlsx(xlsx, *SETTINGS) }
      assert_lets_threads_run("create_user_model_from_xlsx") { IronCalc.create_user_model_from_xlsx(xlsx, *SETTINGS) }
    end
  end

  def test_loads_at_the_same_time
    self.class.xlsx
    models = Array.new(4) { Thread.new { load_xlsx } }.map(&:value)
    [1, ROWS / 2, ROWS].each do |row|
      expected = (1..3).map { self.class.source.get_cell_value_by_index(0, row, _1) }
      models.each { |model| assert_equal expected, (1..3).map { model.get_cell_value_by_index(0, row, _1) } }
    end
  end

  def test_the_bytes_can_change_during_a_load
    bytes = self.class.xlsx.dup
    value = nil
    load = Thread.new { value = IronCalc.load_from_xlsx_bytes(bytes, "big", *SETTINGS).get_cell_value_by_index(0, 1, 1) }
    Thread.pass until load.stop? || value
    bytes.replace("\0" * bytes.bytesize)
    load.join
    assert_equal 1.0, value
  end

  def test_a_failed_load_raises_in_its_own_thread
    errors = Array.new(4) do
      Thread.new do
        IronCalc.load_from_xlsx_bytes("not a zip", "x", *SETTINGS)
      rescue IronCalc::Error => e
        e
      end
    end
    errors.each { assert_instance_of IronCalc::Error, _1.value }
  end

  def test_an_interrupted_load_raises
    self.class.xlsx
    assert_raises(Timeout::Error) { Timeout.timeout(0.02) { load_xlsx } }
    assert_equal 1.0, load_xlsx.get_cell_value_by_index(0, 1, 1)
  end

  # A child forked during the process's first load can load too. Each trial
  # starts from a process that has loaded nothing.
  def test_a_fork_during_the_first_load
    skip "no fork" unless Process.respond_to?(:fork)
    script = <<~'RUBY'
      require "ironcalc"
      bytes = $stdin.binmode.read
      now = -> { Process.clock_gettime(Process::CLOCK_MONOTONIC) }
      60.times do |i|
        trial = fork do
          loader = Thread.new { IronCalc.load_from_bytes(bytes, "en") }
          start = now.call
          Thread.pass while now.call - start < i * 0.00002
          child = fork { IronCalc.load_from_bytes(bytes, "en") && exit!(0) }
          Thread.new { sleep(10) && Process.kill(:KILL, child) }
          Process.wait(child)
          loaded = $?.success?
          loader.join
          exit!(loaded ? 0 : 1)
        end
        Process.wait(trial)
        abort "the child hung in trial #{i}" unless $?.success?
      end
    RUBY
    bytes = IronCalc.create("small", *SETTINGS).to_bytes
    command = [RbConfig.ruby, *$LOAD_PATH.map { "-I#{_1}" }, "-e", script]
    out, status = Open3.capture2e(*command, stdin_data: bytes, binmode: true)
    assert status.success?, out
  end
end
