//! Operations that compiled code has forms of its own for do what they do in Node, whose output is kept beside
//! the programs.
use lumen_js::Completion;

#[path = "support/mode.rs"]
mod mode;
use mode::Mode;

fn check(name: &str, program: &str, expected: &str) {
    mode::on_program_stack(|| check_tiers(name, program, expected));
}

fn check_tiers(name: &str, program: &str, expected: &str) {
    let modes = [
        Mode::Bytecode,
        #[cfg(feature = "jit")]
        Mode::Hot,
        #[cfg(feature = "jit")]
        Mode::Eager,
    ];
    for mode in modes {
        let mut engine = mode.engine(0);
        // A script of its own, or the program would lose a directive at its start.
        let console = "const printed = [], console = { log(...texts) { let line = ''; for (let i = 0; i < texts.length; i++) line += (i ? ' ' : '') + String(texts[i]); printed.push(line); } };";
        for (source, wanted) in [(console, None), (program, None), ("printed.join('\\n').trimEnd()", Some(expected.trim_end()))] {
            match engine.eval(source, false).unwrap() {
                Completion::Value(value) => {
                    let value = lumen_js::well_formed_utf8(&value);
                    assert_eq!(wanted.unwrap_or(&value), value, "{name}, {mode:?}");
                }
                Completion::Throw { name: error, message } => panic!("{name}, {mode:?}: {error}: {message}"),
            }
        }
    }
}

macro_rules! programs {
    ($($name:ident)*) => {$(
        #[test]
        fn $name() {
            let program = include_str!(concat!("fixtures/compiled/", stringify!($name), ".js"));
            check(stringify!($name), program, include_str!(concat!("fixtures/compiled/", stringify!($name), ".txt")));
        }
    )*};
}

#[test]
fn arguments_object() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/arguments_object.js");
    check("arguments_object", program, include_str!("fixtures/compiled/arguments_object.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn called_with_more() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/called_with_more.js");
    check("called_with_more", program, include_str!("fixtures/compiled/called_with_more.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn parsed_objects() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/parsed_objects.js");
    check("parsed_objects", program, include_str!("fixtures/compiled/parsed_objects.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn joined_objects() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/joined_objects.js");
    check("joined_objects", program, include_str!("fixtures/compiled/joined_objects.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn tested_patterns() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/tested_patterns.js");
    check("tested_patterns", program, include_str!("fixtures/compiled/tested_patterns.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn inherited_collection_methods() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/inherited_collection_methods.js");
    check("inherited_collection_methods", program, include_str!("fixtures/compiled/inherited_collection_methods.txt"));
}

#[test]
fn library_intrinsics() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/library_intrinsics.js");
    check("library_intrinsics", program, include_str!("fixtures/compiled/library_intrinsics.txt"));
}

#[test]
fn map_entries() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/map_entries.js");
    check("map_entries", program, include_str!("fixtures/compiled/map_entries.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn numbered_keys() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/numbered_keys.js");
    check("numbered_keys", program, include_str!("fixtures/compiled/numbered_keys.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn calls_with_lists() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/calls_with_lists.js");
    check("calls_with_lists", program, include_str!("fixtures/compiled/calls_with_lists.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn functions_bound_to_values() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/functions_bound_to_values.js");
    check("functions_bound_to_values", program, include_str!("fixtures/compiled/functions_bound_to_values.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn texts_joined_twice() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/texts_joined_twice.js");
    check("texts_joined_twice", program, include_str!("fixtures/compiled/texts_joined_twice.txt"));
}

#[test]
fn date_entries() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/date_entries.js");
    check("date_entries", program, include_str!("fixtures/compiled/date_entries.txt"));
}

#[test]
fn delete_closed() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/delete_closed.js");
    check("delete_closed", program, include_str!("fixtures/compiled/delete_closed.txt"));
}

#[test]
fn match_cursor() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/match_cursor.js");
    check("match_cursor", program, include_str!("fixtures/compiled/match_cursor.txt"));
}

#[test]
fn replace_positions() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/replace_positions.js");
    check("replace_positions", program, include_str!("fixtures/compiled/replace_positions.txt"));
}

#[test]
fn match_candidates() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/match_candidates.js");
    check("match_candidates", program, include_str!("fixtures/compiled/match_candidates.txt"));
}

#[test]
fn texts_in_place() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/texts_in_place.js");
    check("texts_in_place", program, include_str!("fixtures/compiled/texts_in_place.txt"));
}

#[test]
fn text_owners() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/text_owners.js");
    check("text_owners", program, include_str!("fixtures/compiled/text_owners.txt"));
}

#[test]
fn key_updates() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/key_updates.js");
    check("key_updates", program, include_str!("fixtures/compiled/key_updates.txt"));
}

#[test]
fn entry_snapshot() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/entry_snapshot.js");
    check("entry_snapshot", program, include_str!("fixtures/compiled/entry_snapshot.txt"));
}

#[test]
fn plain_search() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/plain_search.js");
    check("plain_search", program, include_str!("fixtures/compiled/plain_search.txt"));
}

#[test]
fn unicode_positions() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/unicode_positions.js");
    check("unicode_positions", program, include_str!("fixtures/compiled/unicode_positions.txt"));
}

#[test]
fn boxed_indices() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/boxed_indices.js");
    check("boxed_indices", program, include_str!("fixtures/compiled/boxed_indices.txt"));
}

#[test]
fn normalize_forms() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/normalize_forms.js");
    check("normalize_forms", program, include_str!("fixtures/compiled/normalize_forms.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn inner_loop_counter() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/inner_loop_counter.js");
    check("inner_loop_counter", program, include_str!("fixtures/compiled/inner_loop_counter.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn refused_writes() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/refused_writes.js");
    check("refused_writes", program, include_str!("fixtures/compiled/refused_writes.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn accessor_on_object_prototype() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/accessor_on_object_prototype.js");
    check("accessor_on_object_prototype", program, include_str!("fixtures/compiled/accessor_on_object_prototype.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn changed_classes() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/changed_classes.js");
    check("changed_classes", program, include_str!("fixtures/compiled/changed_classes.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn changed_initializers() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/changed_initializers.js");
    check("changed_initializers", program, include_str!("fixtures/compiled/changed_initializers.txt"));
}

#[test]
fn changed_private_instances() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/changed_private_instances.js");
    check("changed_private_instances", program, include_str!("fixtures/compiled/changed_private_instances.txt"));
}

#[test]
fn changed_frame_exits() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/changed_frame_exits.js");
    check("changed_frame_exits", program, include_str!("fixtures/compiled/changed_frame_exits.txt"));
}

#[test]
fn changed_local_instances() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/changed_local_instances.js");
    check("changed_local_instances", program, include_str!("fixtures/compiled/changed_local_instances.txt"));
}

#[test]
fn changed_parents() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/changed_parents.js");
    check("changed_parents", program, include_str!("fixtures/compiled/changed_parents.txt"));
}

#[test]
fn changed_field_regions() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/changed_field_regions.js");
    check("changed_field_regions", program, include_str!("fixtures/compiled/changed_field_regions.txt"));
}

#[test]
fn changed_results() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/changed_results.js");
    check("changed_results", program, include_str!("fixtures/compiled/changed_results.txt"));
}

#[test]
fn changed_forwarding() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/changed_forwarding.js");
    check("changed_forwarding", program, include_str!("fixtures/compiled/changed_forwarding.txt"));
}

#[test]
fn changed_declared_fields() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/changed_declared_fields.js");
    check("changed_declared_fields", program, include_str!("fixtures/compiled/changed_declared_fields.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn handed_values() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/handed_values.js");
    check("handed_values", program, include_str!("fixtures/compiled/handed_values.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn changed_library() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/changed_library.js");
    check("changed_library", program, include_str!("fixtures/compiled/changed_library.txt"));
}

#[test]
fn live_words_across_guards_and_exceptional_calls() {
    check("live words", r#"
        let effects = 0;
        function left() { effects++; return 7; }
        function combine(a, n, b, fail) {
            if (a !== b) throw 0;
            if (fail) throw a;
            return n + b.value;
        }
        function visit(o, fail) {
            const saved = o.box;
            return combine(saved, left() + o.x * 2, saved, fail);
        }
        const original = { value: 11 };
        const o = { box: original, x: 3 };
        let sum = 0;
        for (let i = 0; i < 80; i++) sum += visit(o, false);
        Object.defineProperty(o, "x", { get() {
            effects += 10;
            o.box = { value: 100 };
            return "4";
        } });
        console.log(sum + visit(o, false));
        o.box = original;
        try { visit(o, true); } catch (e) { console.log(e === original); }
        console.log(effects);
    "#, "1946\ntrue\n102");
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn loop_reads_after_guard() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/loop_reads_after_guard.js");
    check("loop_reads_after_guard", program, include_str!("fixtures/compiled/loop_reads_after_guard.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn early_returns() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/early_returns.js");
    check("early_returns", program, include_str!("fixtures/compiled/early_returns.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn replaced_members() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/replaced_members.js");
    check("replaced_members", program, include_str!("fixtures/compiled/replaced_members.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn single_variables() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/single_variables.js");
    check("single_variables", program, include_str!("fixtures/compiled/single_variables.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn converted_arguments() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/converted_arguments.js");
    check("converted_arguments", program, include_str!("fixtures/compiled/converted_arguments.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn field_work() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/field_work.js");
    check("field_work", program, include_str!("fixtures/compiled/field_work.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn made_views() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/made_views.js");
    check("made_views", program, include_str!("fixtures/compiled/made_views.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn bases() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/bases.js");
    check("bases", program, include_str!("fixtures/compiled/bases.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn replaced_iteration() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/replaced_iteration.js");
    check("replaced_iteration", program, include_str!("fixtures/compiled/replaced_iteration.txt"));
}

/// Exercise the same length changes in the bytecode engines and in standalone code.
#[test]
fn changed_lengths() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/changed_lengths.js");
    check("changed_lengths", program, include_str!("fixtures/compiled/changed_lengths.txt"));
}

#[test]
fn changed_boxed_fields() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/changed_boxed_fields.js");
    check("changed_boxed_fields", program, include_str!("fixtures/compiled/changed_boxed_fields.txt"));
}

#[test]
fn changed_prototype_keys() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/changed_prototype_keys.js");
    check("changed_prototype_keys", program, include_str!("fixtures/compiled/changed_prototype_keys.txt"));
}

#[test]
fn function_spelling() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/function_spelling.js");
    check("function_spelling", program, include_str!("fixtures/compiled/function_spelling.txt"));
}

#[test]
fn field_stores() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/field_stores.js");
    check("field_stores", program, include_str!("fixtures/compiled/field_stores.txt"));
}

#[test]
fn changed_owners() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/changed_owners.js");
    check("changed_owners", program, include_str!("fixtures/compiled/changed_owners.txt"));
}

#[test]
fn joined_owners() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/joined_owners.js");
    check("joined_owners", program, include_str!("fixtures/compiled/joined_owners.txt"));
}

#[test]
fn moved_entries() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/moved_entries.js");
    check("moved_entries", program, include_str!("fixtures/compiled/moved_entries.txt"));
}

#[test]
fn held_registers() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/held_registers.js");
    check("held_registers", program, include_str!("fixtures/compiled/held_registers.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn relied_names() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/relied_names.js");
    check("relied_names", program, include_str!("fixtures/compiled/relied_names.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn joined_lists() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/joined_lists.js");
    check("joined_lists", program, include_str!("fixtures/compiled/joined_lists.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn call_and_apply() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/call_and_apply.js");
    check("call_and_apply", program, include_str!("fixtures/compiled/call_and_apply.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn joined_classes() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/joined_classes.js");
    check("joined_classes", program, include_str!("fixtures/compiled/joined_classes.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn inherited_setters() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/inherited_setters.js");
    check("inherited_setters", program, include_str!("fixtures/compiled/inherited_setters.txt"));
}

/// The program is also one of those that are compiled ahead of time.
#[test]
fn instances_in_loops() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/instances_in_loops.js");
    check("instances_in_loops", program, include_str!("fixtures/compiled/instances_in_loops.txt"));
}

/// Classes that appear, change and go between the instances that a loop makes of them.
#[test]
fn classes_in_loops() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/classes_in_loops.js");
    check("classes_in_loops", program, include_str!("fixtures/compiled/classes_in_loops.txt"));
}

/// Texts joined with texts and numbers, at the seams of surrogate pairs and into texts that others hold.
#[test]
fn texts_and_numbers() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/texts_and_numbers.js");
    check("texts_and_numbers", program, include_str!("fixtures/compiled/texts_and_numbers.txt"));
}

/// Elements and characters of texts, whose cursors and loans a loop keeps.
#[test]
fn text_elements() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/text_elements.js");
    check("text_elements", program, include_str!("fixtures/compiled/text_elements.txt"));
}

/// Fields under names that the program makes, and what enumeration shows of them.
#[test]
fn text_keys() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/text_keys.js");
    check("text_keys", program, include_str!("fixtures/compiled/text_keys.txt"));
}

/// Fields under symbols and texts that only exist as the program runs, more of them than are kept as names, and
/// writing them as JSON.
#[test]
fn names_made() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/names_made.js");
    check("names_made", program, include_str!("fixtures/compiled/names_made.txt"));
}

/// What the function that a sort gets can give and do, and the order of texts by their units.
#[test]
fn sort_functions() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/sort_functions.js");
    check("sort_functions", program, include_str!("fixtures/compiled/sort_functions.txt"));
}

/// The order of texts for people.
#[test]
fn text_collation() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/text_collation.js");
    check("text_collation", program, include_str!("fixtures/compiled/text_collation.txt"));
}

/// What enumeration shows of the fields that a list has beside its elements.
#[test]
fn list_fields() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/list_fields.js");
    check("list_fields", program, include_str!("fixtures/compiled/list_fields.txt"));
}

/// Objects that lose fields, also while something goes over them.
#[test]
fn field_removal() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/field_removal.js");
    check("field_removal", program, include_str!("fixtures/compiled/field_removal.txt"));
}

/// Fields named by numbers, which come first and in order.
#[test]
fn numbered_fields() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/numbered_fields.js");
    check("numbered_fields", program, include_str!("fixtures/compiled/numbered_fields.txt"));
}

/// Loops that move the end of a list.
#[test]
fn list_ends() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/list_ends.js");
    check("list_ends", program, include_str!("fixtures/compiled/list_ends.txt"));
}

/// Objects that are used as dictionaries, with names made as the program runs.
#[test]
fn dictionaries() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/dictionaries.js");
    check("dictionaries", program, include_str!("fixtures/compiled/dictionaries.txt"));
}

/// Results of matches as the lists with fields that they are.
#[test]
fn match_results() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/match_results.js");
    check("match_results", program, include_str!("fixtures/compiled/match_results.txt"));
}

/// Expressions written out in the program, over texts of every width.
#[test]
fn regex_literals() {
    let program = include_str!("../../../examples/console-gc/programs/javascript/regex_literals.js");
    check("regex_literals", program, include_str!("fixtures/compiled/regex_literals.txt"));
}

programs! {
    json_packed_values
    absent_fields added_elements argument_lists bound_functions chosen_elements converted_objects decimal_input
    counted_as_numbers counted_results decimal_output deep_objects element_searches inherited_names instances
    iterators joined_texts json_records lengths_and_signs list_callbacks list_steps lists_with_holes loops_over_lists math_arguments
    names_visited number_natives numbered_literals numeric_comparators objects_or_numbers primitive_fields return_on_a_rare_way
    scopes_apart setters sorted_text_keys super_lookups text_numbers text_parts truths values_before_throws
    values_past_throws ordered_runs word_readers missing_numbers shared_elements rest_patterns list_layouts
    super_around_classes classes_in_a_row cycles_with_closures odd_prototypes_and_names
    instances_of_classes fields_of_class_objects membership methods_of_several_classes private_members super_members objects_as_keys replaced_fields named_list_methods quick_list_methods
    proven_positions number_keys matches_used_again made_of_values given_functions library_receivers methods_moved copies_and_integrity view_slices
}
