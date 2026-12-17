TESTS := /Users/themoretheless/Documents/Sources/rush/build/tests

.PHONY: all sync test bench

all: sync

sync: rrrah_color.r rrrah_develop.r worker_body.in.r core_tests.in.r core_benches.in.r
	@mkdir -p tests benches
	printf 'use math\n\n' > rrrah_worker.r.tmp
	cat rrrah_color.r rrrah_develop.r worker_body.in.r >> rrrah_worker.r.tmp
	mv rrrah_worker.r.tmp rrrah_worker.r
	printf 'use airbug\n\n' > tests/test_rrrah_core.r.tmp
	cat rrrah_color.r rrrah_develop.r core_tests.in.r >> tests/test_rrrah_core.r.tmp
	mv tests/test_rrrah_core.r.tmp tests/test_rrrah_core.r
	printf 'use airbug\n\n' > benches/bench_rrrah_core.r.tmp
	cat rrrah_color.r rrrah_develop.r core_benches.in.r >> benches/bench_rrrah_core.r.tmp
	mv benches/bench_rrrah_core.r.tmp benches/bench_rrrah_core.r

test: sync
	$(TESTS) --root .

bench: sync
	$(TESTS) bench --root . --job short
