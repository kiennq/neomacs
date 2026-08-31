use std::rc::Rc;

use crate::emacs_core::bytecode::ByteCodeFunction;
use crate::emacs_core::bytecode::ByteCodeFunctionExt;
use crate::emacs_core::bytecode::StackDepth;
use crate::emacs_core::bytecode::opcode::Op;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::eval::Context;
use crate::emacs_core::jit::RuntimeStateTieringExt;
use crate::emacs_core::jit::{Plan, hot_threshold, native_cache};
use neovm_value::intern::intern;
use neovm_value::value::{LambdaParams, Value};

fn test_bytecode(name: &str) -> ByteCodeFunction {
    let mut func = ByteCodeFunction::new(LambdaParams {
        required: vec![intern("arg")],
        optional: Vec::new(),
        rest: None,
    });
    func.set_lexical(true);
    func.set_ops(vec![Op::StackRef(0), Op::Return]);
    func.set_max_stack(StackDepth::for_test(4));
    let _ = name;
    func
}

#[test]
fn failed_native_cache_prewarm_does_not_insert_or_lower_the_jit_threshold() {
    crate::test_utils::init_test_tracing();
    let _lock = native_cache::test_lock();
    native_cache::reset_for_test();

    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let sym = intern("failed-native-cache-prewarm");
    let func = test_bytecode("failed-native-cache-prewarm");
    let function = Value::make_bytecode(func.clone());

    native_cache::install_index(native_cache::GenerationIndex {
        generations: vec![native_cache::IndexedGeneration {
            generation_id: native_cache::GenerationId(1),
            created_unix_secs: 1,
            leaves: vec![native_cache::IndexedLeaf {
                generation_id: native_cache::GenerationId(1),
                created_unix_secs: 1,
                prekey: native_cache::FunctionPrekey::new(
                    "failed-native-cache-prewarm",
                    1,
                    func.executable_ops().len(),
                ),
                content_hash: native_cache::ContentHash(0xdead),
                variant_hash: native_cache::VariantHash(0),
                arity: 1,
                entry_symbol: "entry".into(),
                descriptor_symbol: "descriptor".into(),
                descriptor_bytes: 0,
                reloc_recipe_bytes: 0,
                spec_site_count: 0,
            }],
        }],
    });
    native_cache::install_lookup_for_test(|_, _, _| native_cache::NativeCacheLookup::Miss);

    ev.obarray.set_symbol_function_id(sym, function);
    assert!(func.jit_runtime().is_native_cache_prewarmed());

    let threshold = hot_threshold();
    func.jit_runtime()
        .set_heat_for_test(threshold.saturating_sub(11));
    assert!(matches!(
        func.jit_runtime()
            .dispatch_sized(func.executable_ops().len()),
        Plan::Compiled
    ));
    let id = func.jit_runtime().compiled_id_or_assign();
    assert_eq!(
        unsafe {
            crate::emacs_core::jit::try_run_compiled(
                &mut ev,
                &func,
                Value::NIL,
                &[Value::make_int(7)],
            )
        }
        .expect("stale prewarm falls back cleanly"),
        None
    );
    assert!(!func.jit_runtime().is_aot_prewarmed());
    assert!(!crate::emacs_core::jit::cache::is_compiled_for_test(id));

    for _ in 0..9 {
        assert!(matches!(
            func.jit_runtime()
                .dispatch_sized(func.executable_ops().len()),
            Plan::Interpret
        ));
    }
    assert!(matches!(
        func.jit_runtime()
            .dispatch_sized(func.executable_ops().len()),
        Plan::Compiled
    ));

    native_cache::reset_for_test();
    crate::emacs_core::jit::cache::clear_with_serial_receipt()
        .expect("test cache clear should have a serial receipt");
}

#[test]
fn successful_native_cache_prewarm_hits_and_executes_on_call_one() {
    crate::test_utils::init_test_tracing();
    let _lock = native_cache::test_lock();
    native_cache::reset_for_test();

    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let sym = intern("successful-native-cache-prewarm");
    let func = test_bytecode("successful-native-cache-prewarm");
    let function = Value::make_bytecode(func.clone());
    let leaf = Rc::new(
        crate::emacs_core::jit::compile::compile_bytecode_function_with(&func, Some(&ev.obarray))
            .expect("test leaf compiles"),
    );
    let content = crate::emacs_core::jit::aot::leaf_content_hash(
        func.executable_ops(),
        func.constants(),
        func.params().named().expect("named params").required.len(),
    )
    .expect("test body has a canonical content hash");

    native_cache::install_index(native_cache::GenerationIndex {
        generations: vec![native_cache::IndexedGeneration {
            generation_id: native_cache::GenerationId(1),
            created_unix_secs: 1,
            leaves: vec![native_cache::IndexedLeaf {
                generation_id: native_cache::GenerationId(1),
                created_unix_secs: 1,
                prekey: native_cache::FunctionPrekey::new(
                    "successful-native-cache-prewarm",
                    1,
                    func.executable_ops().len(),
                ),
                content_hash: native_cache::ContentHash(content),
                variant_hash: native_cache::VariantHash(0),
                arity: 1,
                entry_symbol: "entry".into(),
                descriptor_symbol: "descriptor".into(),
                descriptor_bytes: 0,
                reloc_recipe_bytes: 0,
                spec_site_count: 0,
            }],
        }],
    });
    native_cache::install_lookup_for_test(move |_, _, _| {
        native_cache::NativeCacheLookup::Hit(Rc::clone(&leaf))
    });

    ev.obarray.set_symbol_function_id(sym, function);
    assert!(func.jit_runtime().is_native_cache_prewarmed());
    assert_eq!(func.jit_runtime().heat(), 0);
    assert!(matches!(
        func.jit_runtime()
            .dispatch_sized(func.executable_ops().len()),
        Plan::Compiled
    ));
    assert!(func.jit_runtime().heat() < hot_threshold());

    let result = unsafe {
        crate::emacs_core::jit::try_run_compiled(&mut ev, &func, Value::NIL, &[Value::make_int(42)])
    }
    .expect("prewarmed leaf runs")
    .expect("prewarmed leaf returns a value");
    assert_eq!(unsafe { Value::from_bits(result) }, Value::make_int(42));
    assert_eq!(native_cache::status().hits, 1);

    native_cache::reset_for_test();
    crate::emacs_core::jit::cache::clear_with_serial_receipt()
        .expect("test cache clear should have a serial receipt");
}
