"""Sanity checks for profiler addresses, metadata and phase boundaries."""
import gzip
import io
import json
from pathlib import Path
import tempfile
import unittest

from inspect_ir import inspect, relate_samples
from profile_services import IDENTITY_PROBE, NAME_PROBE, guest_name, heap_windows, layout_counts, phase_names, source, twin_units
from sample_cpu import caller_candidate, observation_paths, timed_samples
from profile_twins import BODY, DIRECT, TWIN, FlowTrace, GuardTrace, direct_probe, tracer


class Samples(unittest.TestCase):
    def test_block_instrumentation_keeps_phis_first_and_skips_unreachable_edges(self):
        rows = ["[llvm] flow 4 bail 71 8\n", "[llvm] flow 4 general 3 19\n",
                "[llvm] flow 4 typed 3 9\n", f"[llvm] order lumen_local_{BODY+4} 0 9 8\n"]
        flow = FlowTrace(rows)
        flow.start(4)
        out = io.BytesIO()
        for line in (b"  br label %13\n", b"13: ; preds = %4\n", b"  %14 = phi i32 [1, %4]\n",
                     b"  %15 = phi i32 [2, %4]\n", b"  br label %16\n", b"16:\n", b"  ret i32 1\n", b"}\n"):
            flow.step(line, out)
            out.write(line)
        flow.finish()
        self.assertIn(b"%15 = phi i32 [2, %4]\n  call void @record_guest(i32 2147483648, i32 -1)\n  br", out.getvalue())
        self.assertEqual([(r["unit"], r["edge"], r["pc"], r["ordinal"]) for r in flow.sites],
                         [(4, "typed", 3, 1), (4, "bail", 71, 2)])
        self.assertIn("#define UNITS 28\n", tracer(4, 3, 5, 6, 8, 5))
        with self.assertRaises(ValueError):
            FlowTrace(rows[:-1])
        with self.assertRaises(ValueError):
            flow = FlowTrace(rows)
            flow.start(4)
            flow.step(b"}", out)

    def test_ownership_probes_classify_slots_before_any_write(self):
        from profile_twins import COPY, CLEAR, REPLACE, owner_probe
        for target, args, wanted in [
            (COPY, "ptr %object.1, i32 4", "ptr %object.1, i32 4, i32 0"),
            (CLEAR, "i32 4, i32 9", "ptr null, i32 4, i32 9"),
            (REPLACE, "i32 4", "ptr null, i32 4, i32 0"),
        ]:
            line = f"  call void @lumen_local_{target}(ptr %0, ptr %base, {args})".encode()
            self.assertEqual(owner_probe(line, BODY + 42, target),
                             f"  call void @record_owner(i32 42, ptr %base, {wanted})\n".encode())
            self.assertEqual(owner_probe(line, TWIN, target), b"")
            with self.assertRaises(ValueError):
                owner_probe(line.replace(b"i32 4", b"i32 %3"), BODY, target)
        source = tracer(4, 3, 0, 0, 0)
        self.assertIn("void record_owner(", source)
        self.assertIn("j < end", source)

    def test_direct_targets_count_original_slots_and_exclude_constructors(self):
        target = DIRECT + 64 + 2
        call = f"  %8 = call i32 @lumen_local_{target}(ptr %0, ptr %frame.2, i32 18, i32 514, i32 5)".encode()
        self.assertEqual(direct_probe(call, BODY + 31, target),
                         b"  call void @record_target(i32 31, i32 50, ptr %frame.2, i32 18)\n")
        self.assertEqual(direct_probe(call, BODY, DIRECT + 32), b"")
        self.assertEqual(direct_probe(call, TWIN, target), b"")
        self.assertEqual(direct_probe(call, BODY, TWIN + 8), b"")
        with self.assertRaises(ValueError):
            direct_probe(call.replace(b"i32 18", b"i32 %18"), BODY, target)
        source = tracer(4, 3, 5, 6, 8)
        self.assertIn("static unsigned native_bucket(", source)
        self.assertIn("native_bucket(payload(regs, at))", source)
        self.assertIn("void record_target(", source)


    def test_archived_ir_keeps_the_original_byte_count_and_hash(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "example.ll"
            content = b"define void @main() {\n  ret void\n}\n"
            path.write_bytes(content)
            original = inspect(path)
            archive = path.with_suffix(".ll.gz")
            archive.write_bytes(gzip.compress(content))
            path.unlink()
            self.assertEqual(inspect(path), original)
            self.assertEqual(inspect(archive), original)
            self.assertEqual(original["bytes"], len(content))

    def test_native_text_counts_check_receiver_and_arity_before_loading_bytes(self):
        c = source(["lumen_d1_call_native", "lumen_d1_get_field"], {0: "x", 1: "y"}, 64, 0)
        self.assertIn("b == 2 && c == (512 | 2)", c)
        self.assertLess(c.index("if (type == 17)"), c.index("memcpy(&cap"))
        self.assertLess(c.index("++units[n]"), c.index("status = lumen_d1_call_native"))
        self.assertIn('count("text_unit", i, units[i])', c)
        self.assertIn('count("field_nil", i, nil_fields[i])', c)

    def test_name_probe_keeps_a_separate_set_of_borrowed_results(self):
        c = source([NAME_PROBE], {0: "brand"}, 64, 0)
        self.assertIn("const void * counted_lumen_v1_lookup_name(", c)
        self.assertIn("lumen_v1_lookup_name(ctx, map, key)", c)
        self.assertIn("++named_probes[status != NULL]", c)
        self.assertNotIn("++probes[status", c)

    def test_map_probe_keeps_its_pointer_result_and_three_arguments(self):
        c = source(["lumen_d1_load", IDENTITY_PROBE], {0: "x", 1: "y"}, 64, 0)
        self.assertIn("const void * counted_lumen_v1_lookup_identity(const Context *ctx, const void *map, const void *key)", c)
        self.assertIn("lumen_v1_lookup_identity(ctx, map, key)", c)
        self.assertIn("++probes[status != NULL]", c)
        self.assertIn("Status counted_lumen_d1_load(", c)

    def test_field_site_layouts_split_hits_by_site_and_count_every_tail_call(self):
        names = {3: "field"}
        received = layout_counts("LAYOUT 123 3 19 7 11 2 3 6 3 6 8 4", names)
        self.assertEqual(received, dict(site=123, name="field", without_slot=19, overflow_hits=7,
                                        slot_hits=[11, 2, 3, 6, 3, 6, 8, 4], calls=69))
        self.assertEqual(layout_counts("LAYOUT 5 8 2 0", names)["name"], "#8")
        c = source(["lumen_d1_get_field", "lumen_d1_get_index"], names, 64, 0)
        self.assertIn("layout_read(field_id, imm, shape)", c)
        self.assertIn("++hinted[name - 1]", c)
        self.assertIn("fputc('\\n', stderr)", c)

    def test_index_probes_keep_input_identity_when_the_destination_aliases_a_key(self):
        c = source(["lumen_d1_get_index"], {0: "brand"}, 64, 0)
        call = c.index("status = lumen_d1_get_index")
        self.assertLess(c.index("constant = name;"), call)
        self.assertLess(c.index("has_slots(r, b)"), call)
        self.assertGreater(c.index("++index_nil[constant - 1]"), call)
        self.assertGreater(c.index("++index_nums[constant - 1]"), call)
        self.assertIn('count("index_shaped", i, index_slots[i])', c)
        self.assertLess(c.index("shaped = has_slots(r, b)"), call)
        self.assertGreater(c.index("if (shaped && value == 0) ++slots_nil"), call)
        self.assertGreater(c.index("if (shaped && numeric(value)) ++slots_num"), call)

    def test_hot_code_uses_preoptimization_block_counts(self):
        counts = {"samples": 17, "object_sha256": "example", "symbols": [
            dict(symbol="body inner", count=5), dict(symbol="callee outer", count=8),
            dict(symbol="runtime", count=4)]}
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "chunk.none.ll"
            labels = "".join(f"{n}:\n" for n in range(1, 1500))
            path.write_text(f"define void @body() {{\n{labels}}}\n"
                            f"define void @callee() {{\n{labels}1500:\n}}\n")
            result = inspect(path, samples=counts)["sampled_functions"]
        self.assertEqual(result["matched_samples"], 13)
        self.assertEqual(result["total_samples"], 17)
        self.assertEqual(result["above"][1500], {"functions": 1, "samples": 8})
        self.assertEqual(result["functions"][0]["name"], "outer")
        with self.assertRaises(ValueError):
            relate_samples({"different": 1}, counts)

    def test_guards_use_source_locations_and_stop_at_the_call(self):
        g, out = GuardTrace(), io.BytesIO()
        count = b"  %2 = load i32, ptr @lumen_state_209_17, align 8"
        branch = b"  br i1 %cond, label %3, label %slow.block"
        for line, at in [(branch, 1), (count, 2), (branch, 3)]:
            g.step(line, at, BODY + 42, None, out)
        g.step(b"  %6 = call i32 @lumen_local_138412049()", 4, BODY + 42, 17, out)
        g.step(branch, 5, BODY + 42, None, out)
        g.step(count, 7, TWIN + 42, None, out)
        g.step(branch, 8, TWIN + 42, None, out)
        self.assertEqual(g.sites, [dict(caller=42, twin=17, start=2, line=3,
                                        on_true="3", on_false="slow.block", taken=0, skipped=0)])
        self.assertIn(b"zext i1 %cond to i32", out.getvalue())
        self.assertIn(b"@record_guest(i32 1073741824, i32 %probe.branch.3)", out.getvalue())

    def test_return_addresses_require_a_direct_guest_call(self):
        labels = {0: "guest", 16: "helper", 32: "twin"}
        kind = {"guest": ("compiled_functions", "example"),
                "twin": ("compiled_twins", "numeric"),
                "helper": ("compiled_helpers", "copy")}
        text = bytearray(48)
        # A relocation, a helper call, a call back to the first label and
        # an apparent call whose displacement does not lead to an entry.
        for at, target in [(2, 7), (16, 21), (33, 0), (40, 4)]:
            text[at] = 0xE8
            text[at + 1:at + 5] = (target - at - 5).to_bytes(4, "little", signed=True)

        def find(*offsets):
            stack = "r:" + ",".join(f"{4096 + n:x}" for n in offsets)
            return caller_candidate(stack, 4096, text, sorted(labels), labels, kind)

        self.assertIsNone(find())
        self.assertIsNone(find(-15, 0, 3, 6, 8, 21, 45, 99))
        self.assertEqual(find(21, 7, 38), ("guest example", 2))
        self.assertEqual(find(45, 38, 7), ("twin numeric", 1))

    def test_unit_numbers_come_from_the_matching_log(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "program.log"
            self.assertEqual(twin_units(path), {})
            path.write_text(
                "[llvm] numeric twin 4 of a::b: (Key { unit: 1, args: [], project: false }, Returns(Num))\n"
                "[llvm] numeric twin 15 of : (Key { project: true, unit: 1, args: [] }, Returns(Bool))\n"
                "[llvm] rejected numeric call to other Key { unit: 2, args: [] }\n", encoding="utf-8")
            self.assertEqual(twin_units(path), {4: 1, 15: 1})
        functions = ["init", "a::b"]
        base = (1 << 27) + 0x10_0000
        self.assertEqual(guest_name(f"lumen_local_{base + 1}", functions), "a::b")
        for value in [base - 1, base + 2, base + 0x30_0000]:
            self.assertIsNone(guest_name(f"lumen_local_{value}", functions))

    def test_heap_totals_account_for_setup_and_warmups_once(self):
        names = ["first", "second"]

        def sample(n, polls):
            return dict(allocations=n, polls=polls, live=n + 2, peak_slab_bytes=n * 8)

        calls = [sample(7, 0), sample(20, 1), sample(40, 4), sample(60, 6)]
        end = sample(70, 8)
        observed = heap_windows(names, calls, end)
        self.assertEqual(observed["outside"], dict(allocations=37, polls=5))
        self.assertEqual(observed["second"]["polls"], 2)
        self.assertEqual(observed["first"]["end_live"], 22)
        with self.assertRaises(RuntimeError):
            heap_windows(names, calls[:-1], end)

    def test_repeated_profiles_align_process_local_ticks_and_reject_missing_clocks(self):
        phases = ["generated", "construction", "production"]
        with tempfile.TemporaryDirectory() as root:
            folder = Path(root)
            for run, start in [(1, 200), (2, 2000)]:
                out, trace, samples = observation_paths(folder, run)
                out.write_text(json.dumps(dict.fromkeys(phases, 10)) + "\n[]\n")
                trace.write_text("".join(f"LSTCLOCK {start + i * 10}\n" for i in range(6)))
                samples.write_text(f"5 4f {start} r:5\n8 - {start + 13} r:\n11 aa {start + 44} r:2\n")
            rows = list(timed_samples(folder, phases, 2))
            self.assertEqual([x[1] for x in rows], ["generated", "outside", "production"] * 2)
            self.assertEqual(rows[3][0:3], (2, "generated", 5))
            trace.write_text("LSTCLOCK 12\n")
            with self.assertRaisesRegex(ValueError, "wall-clock"):
                list(timed_samples(folder, phases, 2))

    def test_incomplete_timing_is_not_a_complete_scene(self):
        with tempfile.TemporaryDirectory() as folder:
            output = Path(folder) / "output"
            metrics = {"generated": 11, "construction": 9, "production": 5}
            output.write_text(json.dumps(metrics) + "\n[]\n", encoding="utf-8")
            self.assertEqual(phase_names(output), list(metrics))
            metrics["firstDraw"] = 22
            output.write_text(json.dumps(metrics) + "\n[]\n", encoding="utf-8")
            with self.assertRaises(ValueError):
                phase_names(output)
            metrics["frames60"] = 40
            output.write_text(json.dumps(metrics) + "\n[]\n", encoding="utf-8")
            self.assertEqual(phase_names(output), list(metrics))


if __name__ == "__main__":
    unittest.main()
