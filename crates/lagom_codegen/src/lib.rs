// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! The Lagom Cranelift backend (M0): LIR -> native object file.
//! Spec anchor: 00 §23.1/§23.2, §22.3; 21.1; 23.5. Values are (tag, payload) pairs; calls return a 3-i64 out triple.

use std::collections::HashMap;

use cranelift::codegen::ir::types::{F32, F64, I16, I32, I64, I8};
use cranelift::codegen::ir::{
    // TODO: re-enable when GlobalValue is used
    Function, StackSlot, TrapCode, UserFuncName,
};
use cranelift::codegen::settings;
use cranelift::codegen::Context;
use cranelift::codegen::isa::CallConv;
use cranelift::prelude::*;
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module};
use cranelift_object::ObjectBuilder;
use cranelift_object::ObjectModule;

use lagom_lir::{
    BlockId, ExportAbi, FormatPart, LirExport, LirFunction, LirInstr, LirOperand, LirProgram,
    LirTerm, SlotId, StrId,
};

// public entry point

/// Verifier flags; ISA-specific values are skipped.
static VERIFY_FLAGS: std::sync::OnceLock<settings::Flags> = std::sync::OnceLock::new();

fn verify_flags() -> &'static settings::Flags {
    VERIFY_FLAGS.get_or_init(|| settings::Flags::new(settings::builder()))
}

/// Compile a lowered LIR program to a native object file. `source` is embedded for dev failure reports.
/// `dev` selects the runtime build mode; `no_pdb` keeps debug-info files out of the output.
pub fn compile(
    lir: &LirProgram,
    source: &str,
    dev: bool,
    _no_pdb: bool,
    target: Option<&str>,
) -> Result<Vec<u8>, String> {
    let mut sb = settings::builder();
    // PIC required: PIE linkers on Linux/macOS reject absolute rt_* relocations
    let _ = sb.set("is_pic", "true");
    let flags = settings::Flags::new(sb);
    let isa_builder = match target {
        None => cranelift_native::builder().map_err(|why| {
            format!("this machine's architecture is not supported by the Cranelift backend: {why}")
        })?,
        Some(triple) => {
            let triple: target_lexicon::Triple = triple.parse().map_err(|e| {
                format!("`{triple}` is not a target triple: {e}")
            })?;
            let name = triple.to_string();
            // cranelift-object 0.122 panics on AArch64 Windows COFF; refuse the target
            if matches!(
                triple.architecture,
                target_lexicon::Architecture::Aarch64(_)
            ) && triple.operating_system == target_lexicon::OperatingSystem::Windows
            {
                return Err(format!(
                    "the Cranelift object writer does not support `{name}` yet \
                     (AArch64 Windows COFF relocations); this target is excluded from the matrix"
                ));
            }
            cranelift::codegen::isa::lookup(triple).map_err(|e| {
                format!("the Cranelift backend cannot target `{name}`: {e}")
            })?
        }
    };
    let isa = isa_builder
        .finish(flags)
        .map_err(|e| format!("Cranelift ISA setup failed: {e}"))?;
    let call_conv = isa.default_call_conv();

    let mut builder = ObjectBuilder::new(
        isa.clone(),
        "lagom_module.o".to_string(),
        cranelift_module::default_libcall_names(),
    )
    .map_err(|e| e.to_string())?;
    builder.per_function_section(true);
    builder.per_data_object_section(true);
    let mut module = ObjectModule::new(builder);
    let rt = RtFns::declare(&mut module, call_conv);

    let mut bx = Backend {
        module,
        call_conv,
        lir,
        dev,
        source_len: source.len(),
        fn_ids: HashMap::new(),
        export_ids: Vec::new(),
        rt,
        strings_blob: None,
        source_blob: None,
        struct_blobs: Vec::new(),
    };

    // data section: string pool, then struct and source blobs
    let pool: Vec<u8> = lir
        .strings
        .iter()
        .flat_map(|s| s.as_bytes().iter().copied().chain(std::iter::once(0)))
        .collect();
    bx.strings_blob = Some(bx.declare_ro(&pool));
    if bx.dev {
        bx.source_blob = Some(bx.declare_ro(source.as_bytes()));
    }
    for (name, fields) in &lir.structs {
        let fields_blob = fields.join("\n");
        let name_blob = bx.declare_ro(name.as_bytes());
        let fields_data = bx.declare_ro(fields_blob.as_bytes());
        bx.struct_blobs.push((
            name_blob,
            name.len() as i64,
            fields_data,
            fields_blob.len() as i64,
        ));
    }

    for f in &lir.functions {
        let sig = user_signature(call_conv, f.params);
        let symbol = mangle_symbol(&f.name);
        let id = bx
            .module
            .declare_function(&symbol, Linkage::Local, &sig)
            .map_err(|e| e.to_string())?;
        bx.fn_ids.insert(f.name.clone(), id);
    }

    // 17.3: one internal C-ABI wrapper per export; the library shim gives it its public name
    for (i, ex) in lir.exports.iter().enumerate() {
        let sig = export_signature(call_conv, ex);
        let symbol = format!("lagom_c_export_{i}");
        let id = bx
            .module
            .declare_function(&symbol, Linkage::Export, &sig)
            .map_err(|e| e.to_string())?;
        bx.export_ids.push(id);
    }

    for f in &lir.functions {
        bx.define_function(f)?;
    }
    // registration body must exist before wrappers; each export calls it via rt_init_once
    let init_id = bx.define_library_init()?;
    for (i, ex) in lir.exports.iter().enumerate() {
        bx.define_export(i, ex, init_id)?;
    }
    bx.define_lagom_main(init_id)?;

    let product = bx.module.finish();

    product
        .emit()
        .map_err(|e| format!("object emission failed: {e}"))
}

/// Mangle a function name into an object symbol; deterministic suffix avoids collisions.
fn mangle_symbol(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .collect();
    format!("lagom_fn_{safe}")
}

/// 17.3: C signature of an exported wrapper (i64/f64).
fn export_machine_type(abi: ExportAbi) -> cranelift::codegen::ir::Type {
    match abi {
        ExportAbi::Decimal => F64,
        ExportAbi::Number | ExportAbi::Text | ExportAbi::Struct(_) => I64,
    }
}

fn export_signature(call_conv: CallConv, ex: &LirExport) -> Signature {
    let mut sig = Signature::new(call_conv);
    for p in &ex.params {
        sig.params.push(AbiParam::new(export_machine_type(*p)));
    }
    if let ExportAbi::Struct(_) = ex.ret {
        // internal wrapper writes the C layout through a trailing out pointer
        sig.params.push(AbiParam::new(I64));
    } else {
        sig.returns.push(AbiParam::new(export_machine_type(ex.ret)));
    }
    sig
}

fn user_signature(call_conv: CallConv, params: usize) -> Signature {
    // out-pointer ABI: (out, tag, payload) per param; three i64s never fit a register return
    let mut sig = Signature::new(call_conv);
    sig.params = vec![AbiParam::new(I64); 1 + 2 * params];
    sig
}

// runtime imports

/// The imported rt_* functions; the linker resolves them against the runtime library.
struct RtFns {
    say: FuncId,
    ask: FuncId,
    clone: FuncId,
    const_text: FuncId,
    cstring_from_text: FuncId,
    cstring_free: FuncId,
    // 17.3: consume a text result into an owned C string
    export_cstring: FuncId,
    text_from_cstring: FuncId,
    binop: FuncId,
    unop: FuncId,
    convert: FuncId,
    random: FuncId,
    first_of: FuncId,
    size_of: FuncId,
    join: FuncId,
    textop: FuncId,
    text_replace: FuncId,
    mathop: FuncId,
    check: FuncId,
    field_get: FuncId,
    field_set: FuncId,
    index_get: FuncId,
    map_entry_at: FuncId,
    index_set: FuncId,
    list_new: FuncId,
    list_push: FuncId,
    map_new: FuncId,
    map_push: FuncId,
    struct_new: FuncId,
    object_new: FuncId,
    object_push: FuncId,
    struct_push: FuncId,
    pair_new: FuncId,
    format_new: FuncId,
    format_push_lit: FuncId,
    format_push_val: FuncId,
    branch_check: FuncId,
    set_fail: FuncId,
    take_fail: FuncId,
    panic_from_fail: FuncId,
    set_dev: FuncId,
    init_once: FuncId,
    register_struct: FuncId,
    register_lambda: FuncId,
    register_deinit: FuncId,
    register_iface_method: FuncId,
    register_iface_fn: FuncId,
    call_iface: FuncId,
    variant_tag: FuncId,
    pair_get: FuncId,
    closure_new: FuncId,
    closure_push: FuncId,
    call_closure: FuncId,
    // 14.2/14.3: tasks and channels
    spawn_task: FuncId,
    drain_tasks: FuncId,
    new_channel: FuncId,
    // 18.3/14.5: raw memory, arenas, atomics
    alloc: FuncId,
    dealloc: FuncId,
    store_raw: FuncId,
    load_byte: FuncId,
    arena_enter: FuncId,
    arena_exit: FuncId,
    arena_free_all: FuncId,
    atomic_new: FuncId,
    atomic_load: FuncId,
    atomic_store: FuncId,
    atomic_update: FuncId,
    atomic_compare_exchange: FuncId,
    send_channel: FuncId,
    receive_channel: FuncId,
    map_list: FuncId,
    combine_list: FuncId,
    split_text: FuncId,
    sort_list: FuncId,
    json_parse: FuncId,
    json_format: FuncId,
    csv_parse: FuncId,
    csv_format: FuncId,
    env_get: FuncId,
    env_all: FuncId,
    time_now: FuncId,
    format_utc: FuncId,
    file_op: FuncId,
    // M2 sockets (handles are numbers)
    net_op: FuncId,
    lom_set_source: FuncId,
    lom_entry: FuncId,
    lom_entry_arg: FuncId,
    lom_entry_end: FuncId,
    lom_exit: FuncId,
    lom_unwind: FuncId,
    lom_bind: FuncId,
}

impl RtFns {
    fn declare(module: &mut ObjectModule, call_conv: CallConv) -> RtFns {
        let i = I64;
        let p = i;
        let imp = |module: &mut ObjectModule, name: &str, params: usize, rets: usize| {
            let mut sig = Signature::new(call_conv);
            sig.params = vec![AbiParam::new(p); params];
            sig.returns = vec![AbiParam::new(i); rets];
            module
                .declare_function(name, Linkage::Import, &sig)
                .expect("runtime import declaration")
        };
        RtFns {
            say: imp(module, "rt_say", 2, 0),
            ask: imp(module, "rt_ask", 4, 1),
            clone: imp(module, "rt_clone", 3, 1),
            const_text: imp(module, "rt_const_text", 3, 1),
            cstring_from_text: imp(module, "rt_cstring_from_text", 1, 1),
            cstring_free: imp(module, "rt_cstring_free", 1, 0),
            export_cstring: imp(module, "rt_export_cstring", 1, 1),
            text_from_cstring: imp(module, "rt_text_from_cstring", 2, 1),
            binop: imp(module, "rt_binop", 7, 1),
            unop: imp(module, "rt_unop", 5, 1),
            convert: imp(module, "rt_convert", 4, 1),
            random: imp(module, "rt_random", 6, 1),
            first_of: imp(module, "rt_first_of", 4, 1),
            size_of: imp(module, "rt_size_of", 4, 1),
            join: imp(module, "rt_join", 4, 1),
            textop: imp(module, "rt_textop", 5, 1),
            text_replace: imp(module, "rt_text_replace", 8, 1),
            mathop: imp(module, "rt_mathop", 5, 1),
            check: imp(module, "rt_check", 9, 0),
            field_get: imp(module, "rt_field_get", 6, 1),
            field_set: imp(module, "rt_field_set", 7, 0),
            index_get: imp(module, "rt_index_get", 6, 1),
            map_entry_at: imp(module, "rt_map_entry_at", 6, 1),
            index_set: imp(module, "rt_index_set", 7, 1),
            list_new: imp(module, "rt_list_new", 1, 1),
            list_push: imp(module, "rt_list_push", 4, 0),
            map_new: imp(module, "rt_map_new", 1, 1),
            map_push: imp(module, "rt_map_push", 6, 0),
            struct_new: imp(module, "rt_struct_new", 3, 1),
            struct_push: imp(module, "rt_struct_push", 5, 0),
            object_new: imp(module, "rt_object_new", 3, 1),
            object_push: imp(module, "rt_object_push", 5, 0),
            pair_new: imp(module, "rt_pair_new", 5, 1),
            format_new: imp(module, "rt_format_new", 1, 1),
            format_push_lit: imp(module, "rt_format_push_lit", 4, 0),
            format_push_val: imp(module, "rt_format_push_val", 4, 0),
            branch_check: imp(module, "rt_branch_check", 2, 1),
            set_fail: imp(module, "rt_set_fail", 2, 0),
            take_fail: imp(module, "rt_take_fail", 1, 1),
            panic_from_fail: imp(module, "rt_panic_from_fail", 1, 0),
            set_dev: imp(module, "rt_set_dev", 1, 0),
            init_once: imp(module, "rt_init_once", 1, 0),
            register_struct: imp(module, "rt_register_struct", 4, 0),
            register_lambda: imp(module, "rt_register_lambda", 3, 0),
            // 10.4: class -> finalizer hook
            register_deinit: imp(module, "rt_register_deinit", 3, 0),
            // 12.3/10.6: vtable rows, callee addresses, dispatcher
            register_iface_method: imp(module, "rt_register_iface_method", 8, 0),
            register_iface_fn: imp(module, "rt_register_iface_fn", 4, 0),
            call_iface: imp(module, "rt_call_iface", 7, 1),
            variant_tag: imp(module, "rt_variant_tag", 4, 1),
            pair_get: imp(module, "rt_pair_get", 5, 1),
            closure_new: imp(module, "rt_closure_new", 3, 1),
            closure_push: imp(module, "rt_closure_push", 3, 0),
            call_closure: imp(module, "rt_call_closure", 6, 1),
            // 14.2/14.3: tasks and channels
            spawn_task: imp(module, "rt_spawn_task", 3, 0),
            drain_tasks: imp(module, "rt_drain_tasks", 2, 1),
            new_channel: imp(module, "rt_new_channel", 1, 0),
            // 18.3/14.5: raw memory, arenas, atomics
            alloc: imp(module, "rt_alloc", 4, 0),
            dealloc: imp(module, "rt_dealloc", 3, 0),
            store_raw: imp(module, "rt_store_raw", 6, 0),
            load_byte: imp(module, "rt_load_byte", 4, 0),
            arena_enter: imp(module, "rt_arena_enter", 1, 0),
            arena_exit: imp(module, "rt_arena_exit", 1, 0),
            arena_free_all: imp(module, "rt_arena_free_all", 1, 0),
            atomic_new: imp(module, "rt_atomic_new", 2, 0),
            atomic_load: imp(module, "rt_atomic_load", 4, 0),
            atomic_store: imp(module, "rt_atomic_store", 5, 0),
            atomic_update: imp(module, "rt_atomic_update", 5, 0),
            atomic_compare_exchange: imp(module, "rt_atomic_compare_exchange", 8, 0),
            send_channel: imp(module, "rt_send_channel", 5, 0),
            receive_channel: imp(module, "rt_receive_channel", 4, 1),
            map_list: imp(module, "rt_map_list", 7, 1),
            combine_list: imp(module, "rt_combine_list", 8, 1),
            split_text: imp(module, "rt_split_text", 6, 1),
            sort_list: imp(module, "rt_sort_list", 4, 1),
            json_parse: imp(module, "rt_json_parse", 4, 1),
            json_format: imp(module, "rt_json_format", 3, 1),
            csv_parse: imp(module, "rt_csv_parse", 4, 1),
            csv_format: imp(module, "rt_csv_format", 3, 1),
            env_get: imp(module, "rt_env_get", 4, 1),
            env_all: imp(module, "rt_env_all", 1, 1),
            time_now: imp(module, "rt_time_now", 2, 1),
            format_utc: imp(module, "rt_format_utc", 4, 1),
            file_op: imp(module, "rt_file_op", 8, 1),
            net_op: imp(module, "rt_net_op", 8, 1),
            lom_set_source: imp(module, "rt_lom_set_source", 2, 0),
            lom_entry: imp(module, "rt_lom_entry", 2, 0),
            lom_entry_arg: imp(module, "rt_lom_entry_arg", 4, 0),
            lom_entry_end: imp(module, "rt_lom_entry_end", 0, 0),
            lom_exit: imp(module, "rt_lom_exit", 4, 0),
            lom_unwind: imp(module, "rt_lom_unwind", 0, 0),
            lom_bind: imp(module, "rt_lom_bind", 5, 0),
        }
    }
}

// backend state

struct Backend<'a> {
    module: ObjectModule,
    call_conv: CallConv,
    lir: &'a LirProgram,
    dev: bool,
    source_len: usize,
    fn_ids: HashMap<String, FuncId>,
    export_ids: Vec<FuncId>,
    rt: RtFns,
    strings_blob: Option<DataId>,
    source_blob: Option<DataId>,
    // (name data, name len, fields data, fields len) per struct
    struct_blobs: Vec<(DataId, i64, DataId, i64)>,
}

/// Per-function emission state (kept separate so calls can borrow &mut Backend).
struct FnState {
    blocks: Vec<Block>,
    vars: Vec<(Variable, Variable)>,
    /// Shared 24-byte (tag, payload, failed) out-area for runtime and user calls.
    out_slot: StackSlot,
    out_ptr: Variable,
    /// Attempt pads: (LIR block, message slot).
    pads: HashMap<usize, SlotId>,
}

impl<'a> Backend<'a> {
    fn declare_ro(&mut self, bytes: &[u8]) -> DataId {
        let id = self
            .module
            .declare_anonymous_data(false, false)
            .expect("data declaration");
        let mut desc = DataDescription::new();
        desc.define(bytes.to_vec().into_boxed_slice());
        desc.set_segment_section(".rodata", ".rodata");
        desc.set_align(8);
        self.module.define_data(id, &desc).expect("data definition");
        id
    }

    /// Runtime address of a data blob; GlobalValue is per-function in 0.122.
    fn data_ptr(&mut self, fb: &mut FunctionBuilder, id: DataId) -> Value {
        let gv = self.module.declare_data_in_func(id, fb.func);
        fb.ins().global_value(I64, gv)
    }

    fn declare_ro_i(
        &mut self,
        fb: &mut FunctionBuilder,
        id: StrId,
    ) -> (Value, Value) {
        let blob = self.strings_blob.expect("string pool declared");
        let s = &self.lir.strings[id.0];
        let offset = self.lir.string_offset(id) as i64;
        let base = self.data_ptr(fb, blob);
        let off = fb.ins().iconst(I64, offset);
        let ptr = fb.ins().iadd(base, off);
        let len = fb.ins().iconst(I64, s.len() as i64);
        (ptr, len)
    }

    fn rt_call(
        &mut self,
        fb: &mut FunctionBuilder,
        id: FuncId,
        args: &[Value],
    ) -> Vec<Value> {
        let fref = self.module.declare_func_in_func(id, fb.func);
        let call = fb.ins().call(fref, args);
        fb.inst_results(call).to_vec()
    }

    // function bodies

    fn define_function(&mut self, f: &'a LirFunction) -> Result<(), String> {
        let id = self.fn_ids[&f.name];
        let mut sig = Signature::new(self.call_conv);
        sig.params = vec![AbiParam::new(I64); 1 + 2 * f.params];
        let mut func = Function::with_name_signature(
            UserFuncName::testcase(Box::leak(mangle_symbol(&f.name).into_boxed_str())),
            sig,
        );

        let mut fbx = FunctionBuilderContext::new();
        let mut fb = FunctionBuilder::new(&mut func, &mut fbx);

        let blocks: Vec<Block> = f.blocks.iter().map(|_| fb.create_block()).collect();
        let out_ptr = fb.declare_var(I64);
        let mut vars: Vec<(Variable, Variable)> = Vec::with_capacity(f.slots);
        for _ in 0..f.slots {
            let t = fb.declare_var(I64);
            let p = fb.declare_var(I64);
            vars.push((t, p));
        }

        let pads: HashMap<usize, SlotId> =
            f.catch_pads.iter().map(|(b, l)| (b.0, *l)).collect();

        // entry block: params as (tag, payload) pairs; slots start as nothing (SSA needs defs)
        fb.switch_to_block(blocks[0]);
        let out_param = fb.append_block_param(blocks[0], I64);
        fb.def_var(out_ptr, out_param);
        for k in 0..f.params {
            let t = fb.append_block_param(blocks[0], I64);
            let p = fb.append_block_param(blocks[0], I64);
            fb.def_var(vars[k].0, t);
            fb.def_var(vars[k].1, p);
        }
        for (t, p) in vars.iter().skip(f.params) {
            let tag = fb.ins().iconst(I64, 4); // TAG_NOTHING
            let pay = fb.ins().iconst(I64, 0);
            fb.def_var(*t, tag);
            fb.def_var(*p, pay);
        }

        let st = FnState {
            blocks,
            vars,
            out_slot: fb
                .create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 24, 3)),
            out_ptr,
            pads,
        };

        for (bi, block) in f.blocks.iter().enumerate() {
            // block 0 is already current; do not re-switch
            if bi != 0 {
                fb.switch_to_block(st.blocks[bi]);
            }
            if let Some(msg) = st.pads.get(&bi) {
                self.take_fail_into(&mut fb, &st, *msg);
            }
            for instr in &block.instrs {
                self.emit_instr(&mut fb, &st, block.pad_on_fail, instr);
            }
            self.emit_term(&mut fb, &st, f, &block.term);
        }

        fb.seal_all_blocks();
        fb.finalize();

        // verify up front so emission bugs report clearly
        let foi: cranelift::codegen::settings::FlagsOrIsa = verify_flags().into();
        if let Err(errors) = cranelift::codegen::verify_function(&mut func, foi) {
            return Err(format!(
                "Cranelift verifier rejected `{}`: {}",
                f.name,
                errors.0.iter().map(|e| e.to_string()).collect::<Vec<_>>().join("; ")
            ));
        }

        let mut ctx = Context::new();
        ctx.func = func;
        self.module
            .define_function(id, &mut ctx)
            .map_err(|e| match e {
                cranelift_module::ModuleError::Compilation(
                    cranelift::codegen::CodegenError::Verifier(errors),
                ) => format!(
                    "verifier rejected `{}`: {}",
                    f.name,
                    errors.0.iter().map(|e| e.to_string()).collect::<Vec<_>>().join("; ")
                ),
                other => other.to_string(),
            })
    }

    /// 17.3: C-ABI wrapper for one export: init once, convert scalars both ways, call the Lagom function.
    fn define_export(
        &mut self,
        index: usize,
        ex: &LirExport,
        init: FuncId,
    ) -> Result<(), String> {
        let id = self.export_ids[index];
        let sig = export_signature(self.call_conv, ex);
        let symbol = format!("lagom_c_export_{index}");
        let mut func = Function::with_name_signature(
            UserFuncName::testcase(Box::leak(symbol.into_boxed_str())),
            sig,
        );
        let mut fbx = FunctionBuilderContext::new();
        let mut fb = FunctionBuilder::new(&mut func, &mut fbx);

        let block = fb.create_block();
        let mut params = Vec::with_capacity(ex.params.len());
        for abi in &ex.params {
            params.push(fb.append_block_param(block, export_machine_type(*abi)));
        }
        let ret_struct_ptr = match ex.ret {
            ExportAbi::Struct(_) => Some(fb.append_block_param(block, I64)),
            _ => None,
        };
        fb.switch_to_block(block);

        // C host may call any export first; rt_init_once makes registration idempotent
        let init_ref = self.module.declare_func_in_func(init, fb.func);
        let init_addr = fb.ins().func_addr(I64, init_ref);
        self.rt_call(&mut fb, self.rt.init_once, &[init_addr]);

        let out_slot = fb.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            24,
            3,
        ));
        let out = fb.ins().stack_addr(I64, out_slot, 0);
        let scratch_slot = fb.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            24,
            3,
        ));
        let scratch = fb.ins().stack_addr(I64, scratch_slot, 0);
        let mut args = Vec::with_capacity(1 + ex.params.len() * 2);
        args.push(out);
        for (abi, value) in ex.params.iter().zip(params) {
            match abi {
                ExportAbi::Number => {
                    args.push(fb.ins().iconst(I64, 0)); // TAG_NUMBER
                    args.push(value);
                }
                ExportAbi::Decimal => {
                    args.push(fb.ins().iconst(I64, 1)); // TAG_DECIMAL
                    args.push(fb.ins().bitcast(I64, MemFlags::new(), value));
                }
                ExportAbi::Text => {
                    let fref = self
                        .module
                        .declare_func_in_func(self.rt.text_from_cstring, fb.func);
                    fb.ins().call(fref, &[out, value]);
                    args.push(fb.ins().stack_load(I64, out_slot, 0));
                    args.push(fb.ins().stack_load(I64, out_slot, 8));
                }
                ExportAbi::Struct(idx) => {
                    // Build the Lagom structure value from the C-layout bytes.
                    let layout = self.lir.export_structs[*idx].clone();
                    let name_blob = self.declare_ro(layout.name.as_bytes());
                    let nptr = self.data_ptr(&mut fb, name_blob);
                    let nlen = fb.ins().iconst(I64, layout.name.len() as i64);
                    self.rt_call(&mut fb, self.rt.struct_new, &[scratch, nptr, nlen]);
                    let s_tag = fb.ins().stack_load(I64, scratch_slot, 0);
                    let s_pay = fb.ins().stack_load(I64, scratch_slot, 8);
                    let zero = fb.ins().iconst(I64, 0);
                    for field in &layout.fields {
                        let off = field.offset as i32;
                        let flags = MemFlags::new();
                        let (tag, payload) = match field.kind {
                            lagom_lir::LirFieldKind::Unsigned(bits) => {
                                let v = match bits {
                                    8 => {
                                        let r = fb.ins().load(I8, flags, value, off);
                                        fb.ins().uextend(I64, r)
                                    }
                                    16 => {
                                        let r = fb.ins().load(I16, flags, value, off);
                                        fb.ins().uextend(I64, r)
                                    }
                                    32 => {
                                        let r = fb.ins().load(I32, flags, value, off);
                                        fb.ins().uextend(I64, r)
                                    }
                                    _ => fb.ins().load(I64, flags, value, off),
                                };
                                (fb.ins().iconst(I64, 0), v)
                            }
                            lagom_lir::LirFieldKind::Signed(bits) => {
                                let v = match bits {
                                    8 => {
                                        let r = fb.ins().load(I8, flags, value, off);
                                        fb.ins().sextend(I64, r)
                                    }
                                    16 => {
                                        let r = fb.ins().load(I16, flags, value, off);
                                        fb.ins().sextend(I64, r)
                                    }
                                    32 => {
                                        let r = fb.ins().load(I32, flags, value, off);
                                        fb.ins().sextend(I64, r)
                                    }
                                    _ => fb.ins().load(I64, flags, value, off),
                                };
                                (fb.ins().iconst(I64, 0), v)
                            }
                            lagom_lir::LirFieldKind::Decimal(32) => {
                                let r = fb.ins().load(I32, flags, value, off);
                                let f = fb.ins().bitcast(F32, MemFlags::new(), r);
                                let d = fb.ins().fpromote(F64, f);
                                let bits = fb.ins().bitcast(I64, MemFlags::new(), d);
                                (fb.ins().iconst(I64, 1), bits)
                            }
                            lagom_lir::LirFieldKind::Decimal(_) => {
                                let bits = fb.ins().load(I64, flags, value, off);
                                (fb.ins().iconst(I64, 1), bits)
                            }
                        };
                        self.rt_call(
                            &mut fb,
                            self.rt.struct_push,
                            &[s_pay, zero, zero, tag, payload],
                        );
                    }
                    args.push(s_tag);
                    args.push(s_pay);
                }
            }
        }

        let callee = self
            .fn_ids
            .get(&ex.function)
            .copied()
            .ok_or_else(|| format!("export `{}` has no compiled function", ex.function))?;
        let fref = self.module.declare_func_in_func(callee, fb.func);
        fb.ins().call(fref, &args);

        // sema refuses can fail on exports; a failed flag here is a compiler bug
        let failed = fb.ins().stack_load(I64, out_slot, 16);
        fb.ins().trapnz(failed, TrapCode::unwrap_user(3));

        match ex.ret {
            ExportAbi::Number => {
                let value = fb.ins().stack_load(I64, out_slot, 8);
                fb.ins().return_(&[value]);
            }
            ExportAbi::Decimal => {
                let bits = fb.ins().stack_load(I64, out_slot, 8);
                let value = fb.ins().bitcast(F64, MemFlags::new(), bits);
                fb.ins().return_(&[value]);
            }
            ExportAbi::Text => {
                let payload = fb.ins().stack_load(I64, out_slot, 8);
                let fref = self
                    .module
                    .declare_func_in_func(self.rt.export_cstring, fb.func);
                let call = fb.ins().call(fref, &[payload]);
                let ptr = fb.inst_results(call)[0];
                fb.ins().return_(&[ptr]);
            }
            ExportAbi::Struct(idx) => {
                // Copy the returned Lagom structure into the C-layout out pointer.
                let layout = self.lir.export_structs[idx].clone();
                let dst = ret_struct_ptr.expect("struct return has an out pointer");
                let s_tag = fb.ins().stack_load(I64, out_slot, 0);
                let s_pay = fb.ins().stack_load(I64, out_slot, 8);
                let zero_line = fb.ins().iconst(I64, 0);
                for field in &layout.fields {
                    let name_blob = self.declare_ro(field.name.as_bytes());
                    let nptr = self.data_ptr(&mut fb, name_blob);
                    let nlen = fb.ins().iconst(I64, field.name.len() as i64);
                    self.rt_call(
                        &mut fb,
                        self.rt.field_get,
                        &[scratch, s_tag, s_pay, nptr, nlen, zero_line],
                    );
                    let fpay = fb.ins().stack_load(I64, scratch_slot, 8);
                    let off = field.offset as i32;
                    let flags = MemFlags::new();
                    match field.kind {
                        lagom_lir::LirFieldKind::Unsigned(bits) | lagom_lir::LirFieldKind::Signed(bits) => {
                            let v = match bits {
                                8 => fb.ins().ireduce(I8, fpay),
                                16 => fb.ins().ireduce(I16, fpay),
                                32 => fb.ins().ireduce(I32, fpay),
                                _ => fpay,
                            };
                            fb.ins().store(flags, v, dst, off);
                        }
                        lagom_lir::LirFieldKind::Decimal(32) => {
                            let d = fb.ins().bitcast(F64, MemFlags::new(), fpay);
                            let f = fb.ins().fdemote(F32, d);
                            let bits = fb.ins().bitcast(I32, MemFlags::new(), f);
                            fb.ins().store(flags, bits, dst, off);
                        }
                        lagom_lir::LirFieldKind::Decimal(_) => {
                            let d = fb.ins().bitcast(F64, MemFlags::new(), fpay);
                            fb.ins().store(flags, d, dst, off);
                        }
                    }
                }
                fb.ins().return_(&[]);
            }
        }

        fb.seal_all_blocks();
        fb.finalize();
        let foi: cranelift::codegen::settings::FlagsOrIsa = verify_flags().into();
        if let Err(errors) = cranelift::codegen::verify_function(&mut func, foi) {
            return Err(format!(
                "Cranelift verifier rejected the export wrapper for `{}`: {}",
                ex.function,
                errors.0.iter().map(|e| e.to_string()).collect::<Vec<_>>().join("; ")
            ));
        }
        let mut ctx = Context::new();
        ctx.func = func;
        self.module
            .define_function(id, &mut ctx)
            .map_err(|e| e.to_string())
    }

    /// 17.3: one-time registration body shared by lagom_main and export wrappers; runs once via rt_init_once.
    fn define_library_init(&mut self) -> Result<FuncId, String> {
        let source_len = self.source_len;
        let sig = Signature::new(self.call_conv);
        let init_id = self
            .module
            .declare_function("lagom_library_init", Linkage::Local, &sig)
            .map_err(|e| e.to_string())?;

        let mut func =
            Function::with_name_signature(UserFuncName::testcase("lagom_library_init"), sig);
        let mut fbx = FunctionBuilderContext::new();
        let mut fb = FunctionBuilder::new(&mut func, &mut fbx);

        let block = fb.create_block();
        fb.switch_to_block(block);

        let dev = fb.ins().iconst(I64, if self.dev { 1 } else { 0 });
        self.rt_call(&mut fb, self.rt.set_dev, &[dev]);

        for (name, name_len, fields, fields_len) in self.struct_blobs.clone() {
            let np = self.data_ptr(&mut fb, name);
            let nl = fb.ins().iconst(I64, name_len);
            let fp = self.data_ptr(&mut fb, fields);
            let fl = fb.ins().iconst(I64, fields_len);
            self.rt_call(&mut fb, self.rt.register_struct, &[np, nl, fp, fl]);
        }

        // 11.1: register synthetic lambdas by name for rt_call_closure
        for f in &self.lir.functions {
            if !f.name.starts_with("%lambda") {
                continue;
            }
            let Some(&id) = self.fn_ids.get(&f.name) else {
                continue;
            };
            let fref = self.module.declare_func_in_func(id, fb.func);
            let addr = fb.ins().func_addr(I64, fref);
            let blob = self.declare_ro(f.name.as_bytes());
            let nptr = self.data_ptr(&mut fb, blob);
            let nlen = fb.ins().iconst(I64, f.name.len() as i64);
            self.rt_call(&mut fb, self.rt.register_lambda, &[addr, nptr, nlen]);
        }

        // 10.4: register deinit functions by class name
        for (class_name, fn_name) in self.lir.deinits.clone() {
            let Some(&id) = self.fn_ids.get(&fn_name) else {
                continue;
            };
            let fref = self.module.declare_func_in_func(id, fb.func);
            let addr = fb.ins().func_addr(I64, fref);
            let cblob = self.declare_ro(class_name.as_bytes());
            let cptr = self.data_ptr(&mut fb, cblob);
            let clen = fb.ins().iconst(I64, class_name.len() as i64);
            self.rt_call(&mut fb, self.rt.register_deinit, &[addr, cptr, clen]);
        }

        // 12.3/10.6: register (interface, class, method) rows and callee addresses
        for (iface, rows) in self.lir.iface_dispatch.clone() {
            for (class, fn_name) in rows {
                let ip = self.declare_ro(iface.as_bytes());
                let cp = self.declare_ro(class.as_bytes());
                // row method is the requirement name; callee is the implementing function
                let m = fn_name
                    .strip_prefix(&format!("method {class} "))
                    .map(|m| m.to_string())
                    .unwrap_or_else(|| fn_name.clone());
                let mp = self.declare_ro(m.as_bytes());
                let fp = self.declare_ro(fn_name.as_bytes());
                let ip = self.data_ptr(&mut fb, ip);
                let il = fb.ins().iconst(I64, iface.len() as i64);
                let cp = self.data_ptr(&mut fb, cp);
                let cl = fb.ins().iconst(I64, class.len() as i64);
                let mp = self.data_ptr(&mut fb, mp);
                let ml = fb.ins().iconst(I64, m.len() as i64);
                let fp = self.data_ptr(&mut fb, fp);
                let fl = fb.ins().iconst(I64, fn_name.len() as i64);
                self.rt_call(
                    &mut fb,
                    self.rt.register_iface_method,
                    &[ip, il, cp, cl, mp, ml, fp, fl],
                );
            }
        }
        for (_, rows) in self.lir.iface_dispatch.clone() {
            for fn_name in rows.into_iter().map(|(_, f)| f).collect::<std::collections::BTreeSet<_>>() {
                let Some(&id) = self.fn_ids.get(&fn_name) else {
                    continue;
                };
                let arity = self
                    .lir
                    .functions
                    .iter()
                    .find(|f| f.name == fn_name)
                    .map(|f| f.params)
                    .unwrap_or(1);
                let fref = self.module.declare_func_in_func(id, fb.func);
                let addr = fb.ins().func_addr(I64, fref);
                let nptr = {
                    let blob = self.declare_ro(fn_name.as_bytes());
                    self.data_ptr(&mut fb, blob)
                };
                let nlen = fb.ins().iconst(I64, fn_name.len() as i64);
                let ar = fb.ins().iconst(I64, arity as i64);
                self.rt_call(
                    &mut fb,
                    self.rt.register_iface_fn,
                    &[addr, nptr, nlen, ar],
                );
            }
        }

        if let Some(src) = self.source_blob {
            let ptr = self.data_ptr(&mut fb, src);
            let len = fb.ins().iconst(I64, source_len as i64);
            self.rt_call(&mut fb, self.rt.lom_set_source, &[ptr, len]);
        }

        fb.ins().return_(&[]);

        fb.seal_all_blocks();
        fb.finalize();
        let mut ctx = Context::new();
        ctx.func = func;
        self.module
            .define_function(init_id, &mut ctx)
            .map_err(|e| format!("emitting `lagom_library_init`: {e}"))?;
        Ok(init_id)
    }

    /// Program entry called by the runtime shim: init once, then the script; a library inits and exits 0.
    fn define_lagom_main(&mut self, init: FuncId) -> Result<(), String> {
        let entry = self.lir.entry.clone();
        let entry_fn = self.fn_ids.get(&entry).copied();

        let mut sig = Signature::new(self.call_conv);
        sig.returns = vec![AbiParam::new(I64)];
        let main_id = self
            .module
            .declare_function("lagom_main", Linkage::Export, &sig)
            .map_err(|e| e.to_string())?;

        let mut func =
            Function::with_name_signature(UserFuncName::testcase("lagom_main"), sig);
        let mut fbx = FunctionBuilderContext::new();
        let mut fb = FunctionBuilder::new(&mut func, &mut fbx);
        let block = fb.create_block();
        fb.switch_to_block(block);

        // same init owner as the export wrappers, whichever entry runs first
        let init_ref = self.module.declare_func_in_func(init, fb.func);
        let init_addr = fb.ins().func_addr(I64, init_ref);
        self.rt_call(&mut fb, self.rt.init_once, &[init_addr]);

        // call the script body if present; no body means success (the out slot would be uninitialized)
        let failed = if let Some(entry_fn) = entry_fn {
            let slot = fb
                .create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 24, 3));
            let out = fb.ins().stack_addr(I64, slot, 0);
            let entry_ref = self.module.declare_func_in_func(entry_fn, fb.func);
            fb.ins().call(entry_ref, &[out]);
            fb.ins().stack_load(I64, slot, 16)
        } else {
            fb.ins().iconst(I64, 0)
        };
        fb.ins().return_(&[failed]);

        fb.seal_all_blocks();
        fb.finalize();
        let mut ctx = Context::new();
        ctx.func = func;
        self.module
            .define_function(main_id, &mut ctx)
            .map_err(|e| match e {
                cranelift_module::ModuleError::Compilation(
                    cranelift::codegen::CodegenError::Verifier(errors),
                ) => format!(
                    "verifier rejected `lagom_main`: {}",
                    errors.0.iter().map(|e| e.to_string()).collect::<Vec<_>>().join("; ")
                ),
                other => other.to_string(),
            })
    }

    // emission

    /// Lower a slot's (tag, payload) pair; pad is the block's failure edge.
    fn operand(
        &mut self,
        fb: &mut FunctionBuilder,
        st: &FnState,
        pad: Option<BlockId>,
        op: &LirOperand,
    ) -> (Value, Value) {
        match op {
            LirOperand::Int(i) => {
                let t = fb.ins().iconst(I64, 0); // TAG_NUMBER
                let p = fb.ins().iconst(I64, *i);
                (t, p)
            }
            LirOperand::FloatBits(bits) => {
                let t = fb.ins().iconst(I64, 1); // TAG_DECIMAL
                let p = fb.ins().iconst(I64, *bits);
                (t, p)
            }
            LirOperand::Bool(b) => {
                let t = fb.ins().iconst(I64, 3); // TAG_BOOLEAN
                let p = fb.ins().iconst(I64, *b as i64);
                (t, p)
            }
            LirOperand::Nothing => {
                let t = fb.ins().iconst(I64, 4); // TAG_NOTHING
                let p = fb.ins().iconst(I64, 0);
                (t, p)
            }
            LirOperand::Str(id) => {
                // text immediate: runtime boxes a pointer from the string pool
                let (ptr, len) = self.declare_ro_i(fb, *id);
                let out = fb.ins().stack_addr(I64, st.out_slot, 0);
                let status = {
                    let results = self.rt_call(fb, self.rt.const_text, &[out, ptr, len]);
                    results[0]
                };
                self.route_failure(fb, st, pad, status, None);
                self.load_out(fb, st)
            }
            LirOperand::Slot(s) => {
                let (t, p) = st.vars[s.0];
                (fb.use_var(t), fb.use_var(p))
            }
        }
    }

    fn load_out(&self, fb: &mut FunctionBuilder, st: &FnState) -> (Value, Value) {
        let tag = fb.ins().stack_load(I64, st.out_slot, 0);
        let pay = fb.ins().stack_load(I64, st.out_slot, 8);
        (tag, pay)
    }

    fn store_pair(&self, fb: &mut FunctionBuilder, st: &FnState, slot: SlotId, pair: (Value, Value)) {
        let (t, p) = st.vars[slot.0];
        fb.def_var(t, pair.0);
        fb.def_var(p, pair.1);
    }

    /// Failure protocol: status == 1 routes to the pad, or crashes with the message (G-19).
    fn route_failure(
        &mut self,
        fb: &mut FunctionBuilder,
        st: &FnState,
        pad: Option<BlockId>,
        status: Value,
        line: Option<i64>,
    ) {
        self.route_failure_mode(fb, st, pad, status, line, false);
    }

    /// True: no-pad failures propagate to the caller (convert); false: crash (G-19).
    fn route_failure_mode(
        &mut self,
        fb: &mut FunctionBuilder,
        st: &FnState,
        pad: Option<BlockId>,
        status: Value,
        line: Option<i64>,
        propagate_when_no_pad: bool,
    ) {
        let one = fb.ins().iconst(I64, 1);
        let failed = fb.ins().icmp(IntCC::Equal, status, one);
        let on_fail = fb.create_block();
        let on_ok = fb.create_block();
        fb.ins().brif(failed, on_fail, &[], on_ok, &[]);

        fb.switch_to_block(on_fail);
        match pad {
            Some(pad) => {
                fb.ins().jump(st.blocks[pad.0], &[]);
            }
            None if propagate_when_no_pad => {
                // propagate to caller: failed = 1; message stays in the fail slot
                let zero = fb.ins().iconst(I64, 0);
                let out = fb.use_var(st.out_ptr);
                fb.ins().store(MemFlags::new(), zero, out, 0);
                fb.ins().store(MemFlags::new(), zero, out, 8);
                fb.ins().store(MemFlags::new(), one, out, 16);
                if self.dev {
                    self.rt_call(fb, self.rt.lom_unwind, &[]);
                }
                fb.ins().return_(&[]);
            }
            None => {
                let ln = fb
                    .ins()
                    .iconst(I64, line.unwrap_or(0).max(0));
                self.rt_call(fb, self.rt.panic_from_fail, &[ln]);
                fb.ins().trap(TrapCode::unwrap_user(1));
            }
        }
        fb.switch_to_block(on_ok);
    }

    fn call_out_status(
        &mut self,
        fb: &mut FunctionBuilder,
        st: &FnState,
        pad: Option<BlockId>,
        id: FuncId,
        rest: &[Value],
        line: Option<i64>,
    ) -> (Value, Value) {
        self.call_out_status_mode(fb, st, pad, id, rest, line, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn call_out_status_mode(
        &mut self,
        fb: &mut FunctionBuilder,
        st: &FnState,
        pad: Option<BlockId>,
        id: FuncId,
        rest: &[Value],
        line: Option<i64>,
        propagate_when_no_pad: bool,
    ) -> (Value, Value) {
        let out = fb.ins().stack_addr(I64, st.out_slot, 0);
        let mut args = vec![out];
        args.extend_from_slice(rest);
        let results = self.rt_call(fb, id, &args);
        let status = results[0];
        self.route_failure_mode(fb, st, pad, status, line, propagate_when_no_pad);
        self.load_out(fb, st)
    }

    fn take_fail_into(&mut self, fb: &mut FunctionBuilder, st: &FnState, slot: SlotId) {
        let out = fb.ins().stack_addr(I64, st.out_slot, 0);
        let results = self.rt_call(fb, self.rt.take_fail, &[out]);
        let status = results[0];
        let zero = fb.ins().iconst(I64, 0);
        let failed = fb.ins().icmp(IntCC::NotEqual, status, zero);
        fb.ins().trapnz(failed, TrapCode::unwrap_user(2));
        let pair = self.load_out(fb, st);
        self.store_pair(fb, st, slot, pair);
    }

    fn emit_instr(
        &mut self,
        fb: &mut FunctionBuilder,
        st: &FnState,
        pad: Option<BlockId>,
        instr: &LirInstr,
    ) {
        match instr {
            LirInstr::Copy { dest, value, .. } => {
                let (t, p) = self.operand(fb, st, pad, value);
                let out = fb.ins().stack_addr(I64, st.out_slot, 0);
                let status = {
                    let results = self.rt_call(fb, self.rt.clone, &[out, t, p]);
                    results[0]
                };
                self.route_failure(fb, st, pad, status, None);
                let pair = self.load_out(fb, st);
                self.store_pair(fb, st, *dest, pair);
            }
            LirInstr::Unary { dest, op, operand, line } => {
                let (vt, vp) = self.operand(fb, st, pad, operand);
                let op_v = fb.ins().iconst(I64, *op);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status(
                    fb,
                    st,
                    pad,
                    self.rt.unop,
                    &[op_v, vt, vp, line_v],
                    Some(*line),
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::Binary { dest, op, left, right, line } => {
                let (lt, lp) = self.operand(fb, st, pad, left);
                let (rt_, rp) = self.operand(fb, st, pad, right);
                let op_v = fb.ins().iconst(I64, *op);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status(
                    fb,
                    st,
                    pad,
                    self.rt.binop,
                    &[op_v, lt, lp, rt_, rp, line_v],
                    Some(*line),
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::Call { dest, callee, args, .. } => {
                let mut call_args = Vec::with_capacity(args.len() * 2);
                for a in args {
                    let (t, p) = self.operand(fb, st, pad, a);
                    call_args.push(t);
                    call_args.push(p);
                }
                let out = fb.ins().stack_addr(I64, st.out_slot, 0);
                let mut call_args2 = vec![out];
                call_args2.extend_from_slice(&call_args);
                let callee_id = self.fn_ids[callee];
                let fref = self.module.declare_func_in_func(callee_id, fb.func);
                let call = fb.ins().call(fref, &call_args2);
                let _ = call;
                let t = fb.ins().stack_load(I64, st.out_slot, 0);
                let p = fb.ins().stack_load(I64, st.out_slot, 8);
                let failed = fb.ins().stack_load(I64, st.out_slot, 16);

                // 13.1: with a pad jump; without one return the failed flag
                let one = fb.ins().iconst(I64, 1);
                let is_failed = fb.ins().icmp(IntCC::Equal, failed, one);
                let on_fail = fb.create_block();
                let on_ok = fb.create_block();
                fb.ins().brif(is_failed, on_fail, &[], on_ok, &[]);

                fb.switch_to_block(on_fail);
                match pad {
                    Some(pad) => {
                        fb.ins().jump(st.blocks[pad.0], &[]);
                    }
                    None => {
                        let z = fb.ins().iconst(I64, 0);
                        let out = fb.use_var(st.out_ptr);
                        fb.ins().store(MemFlags::new(), z, out, 0);
                        fb.ins().store(MemFlags::new(), z, out, 8);
                        fb.ins().store(MemFlags::new(), one, out, 16);
                        fb.ins().return_(&[]);
                    }
                }
                fb.switch_to_block(on_ok);
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::CallForeign {
                dest,
                symbol,
                args,
                arg_decimals,
                arg_strings,
                ret_decimal,
                ret_string,
                ..
            } => {
                // 17.2: direct C call; driver links the declared library
                let mut sig = self.module.make_signature();
                sig.call_conv = self.call_conv;
                for dec in arg_decimals {
                    sig.params.push(AbiParam::new(if *dec { F64 } else { I64 }));
                }
                sig.returns.push(AbiParam::new(if *ret_decimal { F64 } else { I64 }));
                let id = self
                    .module
                    .declare_function(symbol, Linkage::Import, &sig)
                    .unwrap_or_else(|e| panic!("declaring C function `{symbol}`: {e}"));
                let fref = self.module.declare_func_in_func(id, fb.func);
                let mut call_args = Vec::with_capacity(args.len());
                let mut string_ptrs = Vec::new();
                for ((a, dec), is_string) in args.iter().zip(arg_decimals).zip(arg_strings) {
                    let (tag, payload) = self.operand(fb, st, pad, a);
                    if *is_string {
                        let fref = self
                            .module
                            .declare_func_in_func(self.rt.cstring_from_text, fb.func);
                        let call = fb.ins().call(fref, &[payload]);
                        let ptr = fb.inst_results(call)[0];
                        string_ptrs.push(ptr);
                        call_args.push(ptr);
                        continue;
                    }
                    call_args.push(if *dec {
                        // C decimal param: number widens to decimal bits; tag picks the conversion
                        let is_decimal = fb.ins().icmp_imm(IntCC::Equal, tag, 1);
                        let bits = fb.ins().bitcast(F64, MemFlags::new(), payload);
                        let widened = fb.ins().fcvt_from_sint(F64, payload);
                        fb.ins().select(is_decimal, bits, widened)
                    } else {
                        payload
                    });
                }
                let call = fb.ins().call(fref, &call_args);
                let result = fb.inst_results(call)[0];
                if *ret_string {
                    let out = fb.ins().stack_addr(I64, st.out_slot, 0);
                    let fref = self
                        .module
                        .declare_func_in_func(self.rt.text_from_cstring, fb.func);
                    fb.ins().call(fref, &[out, result]);
                    let tag = fb.ins().stack_load(I64, st.out_slot, 0);
                    let payload = fb.ins().stack_load(I64, st.out_slot, 8);
                    self.store_pair(fb, st, *dest, (tag, payload));
                } else {
                    let (tag, payload) = if *ret_decimal {
                        let tag = fb.ins().iconst(I64, 1);
                        let payload = fb.ins().bitcast(I64, MemFlags::new(), result);
                        (tag, payload)
                    } else {
                        let tag = fb.ins().iconst(I64, 0);
                        (tag, result)
                    };
                    self.store_pair(fb, st, *dest, (tag, payload));
                }
                // free arg copies after copying the result: C may return a pointer into its input
                for ptr in string_ptrs {
                    let fref = self
                        .module
                        .declare_func_in_func(self.rt.cstring_free, fb.func);
                    fb.ins().call(fref, &[ptr]);
                }
            }
            LirInstr::CallIface { dest, iface, method, args, line } => {
                // 12.3/10.6: pass (tag, payload) pairs on the stack; runtime resolves the receiver's class
                let mut packed = Vec::with_capacity(args.len() * 2);
                for a in args {
                    let (t, p) = self.operand(fb, st, pad, a);
                    packed.push(t);
                    packed.push(p);
                }
                let argc = args.len();
                let arg_slot = fb.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    (argc * 16).max(16) as u32,
                    3,
                ));
                let arg_base = fb.ins().stack_addr(I64, arg_slot, 0);
                for (i, pair) in packed.chunks(2).enumerate() {
                    fb.ins().store(MemFlags::new(), pair[0], arg_base, (i * 16) as i32);
                    fb.ins().store(MemFlags::new(), pair[1], arg_base, (i * 16 + 8) as i32);
                }
                let ip = self.declare_ro(iface.as_bytes());
                let mp = self.declare_ro(method.as_bytes());
                let ip = self.data_ptr(fb, ip);
                let il = fb.ins().iconst(I64, iface.len() as i64);
                let mp = self.data_ptr(fb, mp);
                let ml = fb.ins().iconst(I64, method.len() as i64);
                let argc_v = fb.ins().iconst(I64, argc as i64);
                let (t, p) = self.call_out_status_mode(
                    fb,
                    st,
                    pad,
                    self.rt.call_iface,
                    &[ip, il, mp, ml, arg_base, argc_v],
                    Some(*line),
                    false,
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::Say { value, .. } => {
                let (t, p) = self.operand(fb, st, pad, value);
                self.rt_call(fb, self.rt.say, &[t, p]);
            }
            LirInstr::Ask { dest, question, line } => {
                let (qt, qp) = self.operand(fb, st, pad, question);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status(fb, st, pad, self.rt.ask, &[qt, qp, line_v], Some(*line));
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::StructNew { dest, name, fields, line } => {
                let (nptr, nlen) = self.declare_ro_i(fb, *name);
                let (t, p) = self.call_out_status(fb, st, pad, self.rt.struct_new, &[nptr, nlen], Some(*line));
                for (fname, value) in fields {
                    let (fptr, flen) = self.declare_ro_i(fb, *fname);
                    let (vt, vp) = self.operand(fb, st, pad, value);
                    self.rt_call(fb, self.rt.struct_push, &[p, fptr, flen, vt, vp]);
                }
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::ObjectNew { dest, name, fields, line } => {
                let (nptr, nlen) = self.declare_ro_i(fb, *name);
                let (t, p) = self.call_out_status(fb, st, pad, self.rt.object_new, &[nptr, nlen], Some(*line));
                for (fname, value) in fields {
                    let (fptr, flen) = self.declare_ro_i(fb, *fname);
                    let (vt, vp) = self.operand(fb, st, pad, value);
                    self.rt_call(fb, self.rt.object_push, &[p, fptr, flen, vt, vp]);
                }
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::FieldGet { dest, base, field, line } => {
                let (bt, bp) = self.operand(fb, st, pad, base);
                let (fptr, flen) = self.declare_ro_i(fb, *field);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status(fb, st, pad, self.rt.field_get, &[bt, bp, fptr, flen, line_v], Some(*line));
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::FieldSet { base, field, value, line } => {
                let (bt, bp) = self.operand(fb, st, pad, &LirOperand::Slot(*base));
                let (fptr, flen) = self.declare_ro_i(fb, *field);
                let (vt, vp) = self.operand(fb, st, pad, value);
                { let line_v = fb.ins().iconst(I64, *line); self.rt_call(fb, self.rt.field_set, &[bt, bp, fptr, flen, vt, vp, line_v]); }
            }
            LirInstr::IndexGet { dest, base, index, line } => {
                let (bt, bp) = self.operand(fb, st, pad, base);
                let (it, ip) = self.operand(fb, st, pad, index);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status(fb, st, pad, self.rt.index_get, &[bt, bp, it, ip, line_v], Some(*line));
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::MapEntryAt { dest, map, index, line } => {
                let (mt, mp) = self.operand(fb, st, pad, map);
                let (it, ip) = self.operand(fb, st, pad, index);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status(
                    fb,
                    st,
                    pad,
                    self.rt.map_entry_at,
                    &[mt, mp, it, ip, line_v],
                    Some(*line),
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::IndexSet { base, index, value, line } => {
                let (bt, bp) = self.operand(fb, st, pad, &LirOperand::Slot(*base));
                let (it, ip) = self.operand(fb, st, pad, index);
                let (vt, vp) = self.operand(fb, st, pad, value);
                let line_v = fb.ins().iconst(I64, *line);
                let status = {
                    let results = self.rt_call(fb, self.rt.index_set, &[bt, bp, it, ip, vt, vp, line_v]);
                    results[0]
                };
                self.route_failure(fb, st, pad, status, Some(*line));
                // field set rebuilds the box in place; tag/payload pair unchanged
            }
            LirInstr::ListNew { dest, elements, line } => {
                let (t, p) = self.call_out_status(fb, st, pad, self.rt.list_new, &[], Some(*line));
                for e in elements {
                    let (et, ep) = self.operand(fb, st, pad, e);
                    self.rt_call(fb, self.rt.list_push, &[t, p, et, ep]);
                }
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::MapNew { dest, entries, line } => {
                let (t, p) = self.call_out_status(fb, st, pad, self.rt.map_new, &[], Some(*line));
                for (k, v) in entries {
                    let (kt, kp) = self.operand(fb, st, pad, k);
                    let (vt, vp) = self.operand(fb, st, pad, v);
                    self.rt_call(fb, self.rt.map_push, &[t, p, kt, kp, vt, vp]);
                }
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::PairNew { dest, first, second, line } => {
                let (at, ap) = self.operand(fb, st, pad, first);
                let (bt, bp) = self.operand(fb, st, pad, second);
                let (t, p) = self.call_out_status(fb, st, pad, self.rt.pair_new, &[at, ap, bt, bp], Some(*line));
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::Format { dest, parts, line } => {
                let (t, p) = self.call_out_status(fb, st, pad, self.rt.format_new, &[], Some(*line));
                for part in parts {
                    match part {
                        FormatPart::Lit(id) => {
                            let (lptr, llen) = self.declare_ro_i(fb, *id);
                            self.rt_call(fb, self.rt.format_push_lit, &[t, p, lptr, llen]);
                        }
                        FormatPart::Value(op) => {
                            let (vt, vp) = self.operand(fb, st, pad, op);
                            self.rt_call(fb, self.rt.format_push_val, &[t, p, vt, vp]);
                        }
                    }
                }
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::Convert { dest, conv, value, line } => {
                let (vt, vp) = self.operand(fb, st, pad, value);
                let conv_v = fb.ins().iconst(I64, *conv);
                let (t, p) = self.call_out_status_mode(
                    fb,
                    st,
                    pad,
                    self.rt.convert,
                    &[conv_v, vt, vp],
                    Some(*line),
                    true,
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::Random { dest, lo, hi, line } => {
                let (lt, lp) = self.operand(fb, st, pad, lo);
                let (ht, hp) = self.operand(fb, st, pad, hi);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) =
                    self.call_out_status(fb, st, pad, self.rt.random, &[lt, lp, ht, hp, line_v], Some(*line));
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::FirstOf { dest, list, line } => {
                let (lt, lp) = self.operand(fb, st, pad, list);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) =
                    self.call_out_status(fb, st, pad, self.rt.first_of, &[lt, lp, line_v], Some(*line));
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::SizeOf { dest, value, line } => {
                let (vt, vp) = self.operand(fb, st, pad, value);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) =
                    self.call_out_status(fb, st, pad, self.rt.size_of, &[vt, vp, line_v], Some(*line));
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::Join { dest, list, line } => {
                let (lt, lp) = self.operand(fb, st, pad, list);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) =
                    self.call_out_status(fb, st, pad, self.rt.join, &[lt, lp, line_v], Some(*line));
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::TextOp { dest, op, value, line } => {
                let (vt, vp) = self.operand(fb, st, pad, value);
                let op_v = fb.ins().iconst(I64, *op);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) =
                    self.call_out_status(fb, st, pad, self.rt.textop, &[op_v, vt, vp, line_v], Some(*line));
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::TextReplace { dest, text, old, new, line } => {
                let (tt, tp) = self.operand(fb, st, pad, text);
                let (ot, op) = self.operand(fb, st, pad, old);
                let (nt, np) = self.operand(fb, st, pad, new);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status(
                    fb,
                    st,
                    pad,
                    self.rt.text_replace,
                    &[tt, tp, ot, op, nt, np, line_v],
                    Some(*line),
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::MathOp { dest, op, value, line } => {
                let (vt, vp) = self.operand(fb, st, pad, value);
                let op_v = fb.ins().iconst(I64, *op);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) =
                    self.call_out_status(fb, st, pad, self.rt.mathop, &[op_v, vt, vp, line_v], Some(*line));
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::Check { value, has_cmp, cmp_op, left, right, line } => {
                let (vt, vp) = self.operand(fb, st, pad, value);
                let (lt, lp) = self.operand(fb, st, pad, left);
                let (rt_, rp) = self.operand(fb, st, pad, right);
                let cmp_v = fb.ins().iconst(I64, *cmp_op);
                let has_v = fb.ins().iconst(I64, *has_cmp as i64);
                let line_v = fb.ins().iconst(I64, *line);
                self.rt_call(fb, self.rt.check, &[vt, vp, lt, lp, rt_, rp, cmp_v, has_v, line_v]);
            }
            LirInstr::VariantTag { dest, value, line } => {
                let (vt, vp) = self.operand(fb, st, pad, value);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) =
                    self.call_out_status(fb, st, pad, self.rt.variant_tag, &[vt, vp, line_v], Some(*line));
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::PairGet { dest, pair, second, line } => {
                let (pt, pp) = self.operand(fb, st, pad, pair);
                let sec_v = fb.ins().iconst(I64, *second as i64);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status(
                    fb,
                    st,
                    pad,
                    self.rt.pair_get,
                    &[pt, pp, sec_v, line_v],
                    Some(*line),
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::MakeClosure { dest, function, captures, line } => {
                let (nptr, nlen) = self.declare_ro_i(fb, *function);
                let (t, p) =
                    self.call_out_status(fb, st, pad, self.rt.closure_new, &[nptr, nlen], Some(*line));
                for c in captures {
                    let (ct, cp) = self.operand(fb, st, pad, c);
                    self.rt_call(fb, self.rt.closure_push, &[p, ct, cp]);
                }
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::CallClosure { dest, f, args, line } => {
                let (ft, fp) = self.operand(fb, st, pad, f);
                let line_v = fb.ins().iconst(I64, *line);
                let argc = args.len();
                let arg_slot = fb.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    (argc * 16).max(16) as u32,
                    3,
                ));
                let arg_base = fb.ins().stack_addr(I64, arg_slot, 0);
                for (i, a) in args.iter().enumerate() {
                    let (at, ap) = self.operand(fb, st, pad, a);
                    fb.ins().store(MemFlags::new(), at, arg_base, (i * 16) as i32);
                    fb.ins().store(MemFlags::new(), ap, arg_base, (i * 16 + 8) as i32);
                }
                let argc_v = fb.ins().iconst(I64, argc as i64);
                let (t, p) = self.call_out_status_mode(
                    fb,
                    st,
                    pad,
                    self.rt.call_closure,
                    &[ft, fp, arg_base, argc_v, line_v],
                    Some(*line),
                    true,
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::SpawnTask { f, keep_going, .. } => {
                let (ft, fp) = self.operand(fb, st, pad, f);
                let kg = fb.ins().iconst(I64, *keep_going as i64);
                self.rt_call(fb, self.rt.spawn_task, &[ft, fp, kg]);
            }
            LirInstr::DrainTasks { line } => {
                let line_v = fb.ins().iconst(I64, *line);
                self.call_out_status_mode(
                    fb,
                    st,
                    pad,
                    self.rt.drain_tasks,
                    &[line_v],
                    Some(*line),
                    true,
                );
            }
            LirInstr::SendChannel { value, channel, line } => {
                let (ct, cp) = self.operand(fb, st, pad, channel);
                let (vt, vp) = self.operand(fb, st, pad, value);
                let line_v = fb.ins().iconst(I64, *line);
                self.rt_call(fb, self.rt.send_channel, &[ct, cp, vt, vp, line_v]);
            }
            LirInstr::ReceiveChannel { dest, channel, line } => {
                let (ct, cp) = self.operand(fb, st, pad, channel);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status_mode(
                    fb,
                    st,
                    pad,
                    self.rt.receive_channel,
                    &[ct, cp, line_v],
                    Some(*line),
                    true,
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::NewChannel { dest, .. } => {
                let out = fb.ins().stack_addr(I64, st.out_slot, 0);
                self.rt_call(fb, self.rt.new_channel, &[out]);
                let t = fb.ins().stack_load(I64, st.out_slot, 0);
                let p = fb.ins().stack_load(I64, st.out_slot, 8);
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::Alloc { dest, size, line } => {
                let out = fb.ins().stack_addr(I64, st.out_slot, 0);
                let (st_, sp) = self.operand(fb, st, pad, size);
                let line_v = fb.ins().iconst(I64, *line);
                let fid = self.rt.alloc;
                self.rt_call(fb, fid, &[out, st_, sp, line_v]);
                let t = fb.ins().stack_load(I64, st.out_slot, 0);
                let p = fb.ins().stack_load(I64, st.out_slot, 8);
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::Dealloc { ptr, line } => {
                let (pt, pp) = self.operand(fb, st, pad, ptr);
                let line_v = fb.ins().iconst(I64, *line);
                let fid = self.rt.dealloc;
                self.rt_call(fb, fid, &[pt, pp, line_v]);
            }
            LirInstr::StoreRaw { ptr, value, byte, line } => {
                let (pt, pp) = self.operand(fb, st, pad, ptr);
                let (vt, vp) = self.operand(fb, st, pad, value);
                let byte_v = fb.ins().iconst(I64, *byte as i64);
                let line_v = fb.ins().iconst(I64, *line);
                let fid = self.rt.store_raw;
                self.rt_call(fb, fid, &[pt, pp, vt, vp, byte_v, line_v]);
            }
            LirInstr::LoadByte { dest, ptr, line } => {
                let out = fb.ins().stack_addr(I64, st.out_slot, 0);
                let (pt, pp) = self.operand(fb, st, pad, ptr);
                let line_v = fb.ins().iconst(I64, *line);
                let fid = self.rt.load_byte;
                self.rt_call(fb, fid, &[out, pt, pp, line_v]);
                let t = fb.ins().stack_load(I64, st.out_slot, 0);
                let p = fb.ins().stack_load(I64, st.out_slot, 8);
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::ArenaEnter { line } => {
                let line_v = fb.ins().iconst(I64, *line);
                let fid = self.rt.arena_enter;
                self.rt_call(fb, fid, &[line_v]);
            }
            LirInstr::ArenaExit { line } => {
                let line_v = fb.ins().iconst(I64, *line);
                let fid = self.rt.arena_exit;
                self.rt_call(fb, fid, &[line_v]);
            }
            LirInstr::ArenaFreeAll { line } => {
                let line_v = fb.ins().iconst(I64, *line);
                let fid = self.rt.arena_free_all;
                self.rt_call(fb, fid, &[line_v]);
            }
            LirInstr::AtomicNew { dest, boolean, .. } => {
                let out = fb.ins().stack_addr(I64, st.out_slot, 0);
                let b_v = fb.ins().iconst(I64, *boolean as i64);
                let fid = self.rt.atomic_new;
                self.rt_call(fb, fid, &[out, b_v]);
                let t = fb.ins().stack_load(I64, st.out_slot, 0);
                let p = fb.ins().stack_load(I64, st.out_slot, 8);
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::AtomicLoad { dest, target, line } => {
                let out = fb.ins().stack_addr(I64, st.out_slot, 0);
                let (tt, tp) = self.operand(fb, st, pad, target);
                let line_v = fb.ins().iconst(I64, *line);
                let fid = self.rt.atomic_load;
                self.rt_call(fb, fid, &[out, tt, tp, line_v]);
                let t = fb.ins().stack_load(I64, st.out_slot, 0);
                let p = fb.ins().stack_load(I64, st.out_slot, 8);
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::AtomicStore { target, value, line } => {
                let (tt, tp) = self.operand(fb, st, pad, target);
                let (vt, vp) = self.operand(fb, st, pad, value);
                let line_v = fb.ins().iconst(I64, *line);
                let fid = self.rt.atomic_store;
                self.rt_call(fb, fid, &[tt, tp, vt, vp, line_v]);
            }
            LirInstr::AtomicUpdate { target, delta, line } => {
                let (tt, tp) = self.operand(fb, st, pad, target);
                let (dt, dp) = self.operand(fb, st, pad, delta);
                let line_v = fb.ins().iconst(I64, *line);
                let fid = self.rt.atomic_update;
                self.rt_call(fb, fid, &[tt, tp, dt, dp, line_v]);
            }
            LirInstr::AtomicCompareExchange { dest, target, expected, replacement, line } => {
                let out = fb.ins().stack_addr(I64, st.out_slot, 0);
                let (tt, tp) = self.operand(fb, st, pad, target);
                let (et, ep) = self.operand(fb, st, pad, expected);
                let (rt_, rp) = self.operand(fb, st, pad, replacement);
                let line_v = fb.ins().iconst(I64, *line);
                let fid = self.rt.atomic_compare_exchange;
                self.rt_call(fb, fid, &[out, tt, tp, et, ep, rt_, rp, line_v]);
                let t = fb.ins().stack_load(I64, st.out_slot, 0);
                let p = fb.ins().stack_load(I64, st.out_slot, 8);
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::MapList { dest, list, f, is_map, line } => {
                let (lt, lp) = self.operand(fb, st, pad, list);
                let (ft, fp) = self.operand(fb, st, pad, f);
                let is_v = fb.ins().iconst(I64, *is_map as i64);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status_mode(
                    fb,
                    st,
                    pad,
                    self.rt.map_list,
                    &[lt, lp, ft, fp, is_v, line_v],
                    Some(*line),
                    true,
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::CombineList { dest, list, start, f, line } => {
                let (lt, lp) = self.operand(fb, st, pad, list);
                let (st_, sp) = self.operand(fb, st, pad, start);
                let (ft, fp) = self.operand(fb, st, pad, f);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status_mode(
                    fb,
                    st,
                    pad,
                    self.rt.combine_list,
                    &[lt, lp, st_, sp, ft, fp, line_v],
                    Some(*line),
                    true,
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::SplitText { dest, text, sep, line } => {
                let (tt, tp) = self.operand(fb, st, pad, text);
                let (spt, spp) = self.operand(fb, st, pad, sep);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status(
                    fb,
                    st,
                    pad,
                    self.rt.split_text,
                    &[tt, tp, spt, spp, line_v],
                    Some(*line),
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::SortList { dest, list, line } => {
                let (lt, lp) = self.operand(fb, st, pad, list);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) =
                    self.call_out_status(fb, st, pad, self.rt.sort_list, &[lt, lp, line_v], Some(*line));
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::JsonParse { dest, text, line } => {
                let (tt, tp) = self.operand(fb, st, pad, text);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status_mode(
                    fb,
                    st,
                    pad,
                    self.rt.json_parse,
                    &[tt, tp, line_v],
                    Some(*line),
                    true,
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::JsonFormat { dest, value, line } => {
                let (vt, vp) = self.operand(fb, st, pad, value);
                let (t, p) =
                    self.call_out_status(fb, st, pad, self.rt.json_format, &[vt, vp], Some(*line));
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::CsvParse { dest, text, line } => {
                let (tt, tp) = self.operand(fb, st, pad, text);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status_mode(
                    fb,
                    st,
                    pad,
                    self.rt.csv_parse,
                    &[tt, tp, line_v],
                    Some(*line),
                    true,
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::CsvFormat { dest, rows, line } => {
                let (rt_, rp) = self.operand(fb, st, pad, rows);
                let (t, p) = self.call_out_status(
                    fb,
                    st,
                    pad,
                    self.rt.csv_format,
                    &[rt_, rp],
                    Some(*line),
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::EnvGet { dest, name, line } => {
                let (nt, np) = self.operand(fb, st, pad, name);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status(
                    fb,
                    st,
                    pad,
                    self.rt.env_get,
                    &[nt, np, line_v],
                    Some(*line),
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::EnvAll { dest, line } => {
                let (t, p) =
                    self.call_out_status(fb, st, pad, self.rt.env_all, &[], Some(*line));
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::TimeNow { dest, monotonic, .. } => {
                let mono_v = fb.ins().iconst(I64, *monotonic as i64);
                let (t, p) = self.call_out_status(
                    fb,
                    st,
                    pad,
                    self.rt.time_now,
                    &[mono_v],
                    None,
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::FormatUtc { dest, millis, line } => {
                let (mt, mp) = self.operand(fb, st, pad, millis);
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status(
                    fb,
                    st,
                    pad,
                    self.rt.format_utc,
                    &[mt, mp, line_v],
                    Some(*line),
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::FileOp { dest, op, a, b, line } => {
                let (at, ap) = self.operand(fb, st, pad, a);
                let op_v = fb.ins().iconst(I64, *op);
                let (bt, bp, has_v): (Value, Value, Value) = match b {
                    Some(bop) => {
                        let (t, p) = self.operand(fb, st, pad, bop);
                        (t, p, fb.ins().iconst(I64, 1))
                    }
                    None => (
                        fb.ins().iconst(I64, 0),
                        fb.ins().iconst(I64, 0),
                        fb.ins().iconst(I64, 0),
                    ),
                };
                let bt = bt;
                let bp = bp;
                let has_v = has_v;
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status_mode(
                    fb,
                    st,
                    pad,
                    self.rt.file_op,
                    &[op_v, at, ap, bt, bp, has_v, line_v],
                    Some(*line),
                    true,
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::NetOp { dest, op, a, b, line } => {
                // net op: status-returning call, op 0 listen .. 6 close
                let (at, ap) = self.operand(fb, st, pad, a);
                let op_v = fb.ins().iconst(I64, *op);
                let (bt, bp, has_v): (Value, Value, Value) = match b {
                    Some(bop) => {
                        let (t, p) = self.operand(fb, st, pad, bop);
                        (t, p, fb.ins().iconst(I64, 1))
                    }
                    None => (
                        fb.ins().iconst(I64, 0),
                        fb.ins().iconst(I64, 0),
                        fb.ins().iconst(I64, 0),
                    ),
                };
                let line_v = fb.ins().iconst(I64, *line);
                let (t, p) = self.call_out_status_mode(
                    fb,
                    st,
                    pad,
                    self.rt.net_op,
                    &[op_v, at, ap, bt, bp, has_v, line_v],
                    Some(*line),
                    true,
                );
                self.store_pair(fb, st, *dest, (t, p));
            }
            LirInstr::LomEntry { function, args } => {
                let (fptr, flen) = self.declare_ro_i(fb, *function);
                self.rt_call(fb, self.rt.lom_entry, &[fptr, flen]);
                for (name, value) in args {
                    let (nptr, nlen) = self.declare_ro_i(fb, *name);
                    let (vt, vp) = self.operand(fb, st, pad, value);
                    self.rt_call(fb, self.rt.lom_entry_arg, &[nptr, nlen, vt, vp]);
                }
                self.rt_call(fb, self.rt.lom_entry_end, &[]);
            }
            LirInstr::LomExit { function, value } => {
                let (fptr, flen) = self.declare_ro_i(fb, *function);
                let (vt, vp) = self.operand(fb, st, pad, value);
                self.rt_call(fb, self.rt.lom_exit, &[fptr, flen, vt, vp]);
            }
            LirInstr::LomBind { name, value, site } => {
                let (nptr, nlen) = self.declare_ro_i(fb, *name);
                let (vt, vp) = self.operand(fb, st, pad, value);
                let site_v = fb.ins().iconst(I64, *site);
                self.rt_call(fb, self.rt.lom_bind, &[nptr, nlen, vt, vp, site_v]);
            }
            LirInstr::LomFail { .. } => {
                // dropped: rt_set_fail already records the failure event
            }
        }
    }

    fn emit_term(&mut self, fb: &mut FunctionBuilder, st: &FnState, _f: &'a LirFunction, term: &LirTerm) {
        match term {
            LirTerm::Goto(target) => {
                fb.ins().jump(st.blocks[target.0], &[]);
            }
            LirTerm::Branch { cond, then, otherwise } => {
                let (ct, cp) = self.operand(fb, st, None, cond);
                let truthy = {
                    let results = self.rt_call(fb, self.rt.branch_check, &[ct, cp]);
                    results[0]
                };
                fb.ins().brif(truthy, st.blocks[then.0], &[], st.blocks[otherwise.0], &[]);
            }
            LirTerm::Break(target) | LirTerm::Continue(target) => {
                fb.ins().jump(st.blocks[target.0], &[]);
            }
            LirTerm::Return(value) => {
                let (t, p) = self.operand(fb, st, None, value);
                let out = fb.use_var(st.out_ptr);
                let zero = fb.ins().iconst(I64, 0);
                // script/test body triple is (nothing, nothing, 0)
                fb.ins().store(MemFlags::new(), t, out, 0);
                fb.ins().store(MemFlags::new(), p, out, 8);
                fb.ins().store(MemFlags::new(), zero, out, 16);
                fb.ins().return_(&[]);
            }
            LirTerm::ReturnFailed { message, line } => {
                let (mt, mp) = self.operand(fb, st, None, message);
                self.rt_call(fb, self.rt.set_fail, &[mt, mp]);
                let zero = fb.ins().iconst(I64, 0);
                let one = fb.ins().iconst(I64, 1);
                let out = fb.use_var(st.out_ptr);
                fb.ins().store(MemFlags::new(), zero, out, 0);
                fb.ins().store(MemFlags::new(), zero, out, 8);
                fb.ins().store(MemFlags::new(), one, out, 16);
                if self.dev {
                    self.rt_call(fb, self.rt.lom_unwind, &[]);
                }
                fb.ins().return_(&[]);
                let _ = line;
            }
            LirTerm::FailInFrame { message, catch } => {
                let (mt, mp) = self.operand(fb, st, None, message);
                self.rt_call(fb, self.rt.set_fail, &[mt, mp]);
                fb.ins().jump(st.blocks[catch.0], &[]);
            }
            LirTerm::Unreachable => {
                fb.ins().trap(TrapCode::unwrap_user(1));
            }
        }
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn mangle_symbol_replaces_non_identifier_characters() {
        assert_eq!(mangle_symbol("double"), "lagom_fn_double");
        assert_eq!(mangle_symbol("greet well"), "lagom_fn_greet_well");
        assert_eq!(mangle_symbol("a-b.c?"), "lagom_fn_a_b_c_");
        assert_eq!(mangle_symbol("already_snake"), "lagom_fn_already_snake");
        assert_eq!(mangle_symbol("café"), "lagom_fn_caf_");
        assert_eq!(mangle_symbol(""), "lagom_fn_");
    }

    #[test]
    fn export_machine_type_maps_number_text_to_i64_and_decimal_to_f64() {
        assert_eq!(export_machine_type(ExportAbi::Number), I64);
        assert_eq!(export_machine_type(ExportAbi::Text), I64);
        assert_eq!(export_machine_type(ExportAbi::Decimal), F64);
    }

    #[test]
    fn export_signature_orders_parameter_types_then_return() {
        let ex = LirExport {
            function: "f".into(),
            symbol: "f".into(),
            params: vec![ExportAbi::Number, ExportAbi::Decimal, ExportAbi::Text],
            ret: ExportAbi::Text,
        };
        let sig = export_signature(CallConv::SystemV, &ex);
        let param_types: Vec<_> = sig.params.iter().map(|p| p.value_type).collect();
        assert_eq!(param_types, vec![I64, F64, I64]);
        assert_eq!(sig.returns.len(), 1);
        assert_eq!(sig.returns[0].value_type, I64, "C string return is a pointer (i64)");

        let decimal_ret = LirExport { ret: ExportAbi::Decimal, params: vec![], ..ex };
        let sig = export_signature(CallConv::SystemV, &decimal_ret);
        assert!(sig.params.is_empty());
        assert_eq!(sig.returns[0].value_type, F64);
    }

    #[test]
    fn user_signature_is_out_pointer_plus_two_i64_per_parameter() {
        for (params, want) in [(0usize, 1usize), (1, 3), (2, 5), (3, 7)] {
            let sig = user_signature(CallConv::SystemV, params);
            assert_eq!(sig.params.len(), want, "{params} params -> {want} i64 args");
            assert!(sig.params.iter().all(|p| p.value_type == I64));
            assert!(sig.returns.is_empty(), "results return through the out pointer");
        }
    }

    #[test]
    fn compile_minimal_empty_program_object() {
        let lir = LirProgram {
            functions: vec![],
            strings: vec![],
            structs: vec![],
            deinits: vec![],
            iface_dispatch: vec![],
            entry: String::new(),
            exports: vec![],
            export_structs: vec![],
        };
        let object = compile(&lir, "", false, true, None).expect("empty program object");
        assert!(!object.is_empty());
        assert!(
            object.windows(b"lagom_main".len()).any(|w| w == b"lagom_main"),
            "entry shim symbol is present"
        );
    }

    #[test]
    fn verify_flags_is_initialized_once() {
        let a = verify_flags() as *const settings::Flags;
        let b = verify_flags() as *const settings::Flags;
        assert_eq!(a, b, "OnceLock returns the same flags instance");
    }
}
