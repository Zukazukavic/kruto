//! The opt-in pretranslated compute bundle (`NATIV64_DXIL_CS_DIR`): the files, their parsing
//! and the cross-check of `bindings.tsv` against `shader.spv`. No Vulkan here, so every
//! refusal is testable without a device.
//!
//! A bundle directory holds
//!
//! * `input.dxbc`: the bytes of the compute stage it stands for (an exact match, never a serial);
//! * `shader.spv`: the SPIR-V, descriptor set 0 only, no push constants, no buffer addresses;
//! * `bindings.tsv`: one row per descriptor, eight whitespace-separated decimal columns
//!   `binding element kind slot offset format stride flags` (`#` starts a comment line);
//! * `samplers.tsv`: four decimal S# words per line, only when a `sampler` row exists.
//!
//! `slot` and `offset` name the descriptor in the compute root table: the table of root
//! parameter `slot`, byte `offset`. A `sampler` row's slot is a dummy, its `offset` indexes
//! `samplers.tsv`, and its format, stride and flags are zero. `format` is the live DXGI format
//! the descriptor must hold (0 for `cbv`), `stride` the structure stride a `raw*` descriptor
//! must hold (0 for the other kinds), `flags` the buffer flags it must hold.
//!
//! Kinds: `cbv` (uniform buffer), `rawsrv` and `rawuav` (R32_UINT texel buffer over the
//! descriptor's exact byte range), `uintsrv` and `uintuav` (typed uint texel buffer),
//! `texfloat` and `texuint` (sampled 2D image), `sampler`.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Cbv,
    RawSrv,
    UintSrv,
    RawUav,
    UintUav,
    TexFloat,
    TexUint,
    Sampler,
}

impl Kind {
    fn parse(s: &str) -> Option<Kind> {
        Some(match s {
            "cbv" => Kind::Cbv,
            "rawsrv" => Kind::RawSrv,
            "uintsrv" => Kind::UintSrv,
            "rawuav" => Kind::RawUav,
            "uintuav" => Kind::UintUav,
            "texfloat" => Kind::TexFloat,
            "texuint" => Kind::TexUint,
            "sampler" => Kind::Sampler,
            _ => return None,
        })
    }

    pub fn is_buffer_view(self) -> bool {
        matches!(
            self,
            Kind::RawSrv | Kind::UintSrv | Kind::RawUav | Kind::UintUav
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub binding: u32,
    pub element: u32,
    pub kind: Kind,
    pub slot: u32,
    pub offset: u32,
    pub format: u32,
    pub stride: u32,
    pub flags: u32,
}

/// One binding of set 0 as the rows describe it: `count` elements `0..count`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    pub binding: u32,
    pub kind: Kind,
    pub count: u32,
}

#[derive(Debug)]
pub struct Bundle {
    /// The compute stage bytes the bundle stands for.
    pub dxbc: Vec<u8>,
    pub words: Vec<u32>,
    pub rows: Vec<Row>,
    pub samplers: Vec<[u32; 4]>,
    pub bindings: Vec<Binding>,
    pub module: Module,
}

fn parse_u32(s: &str, what: &str, line: usize) -> Result<u32, String> {
    s.parse::<u32>()
        .map_err(|_| format!("line {line}: {what} `{s}` is not a decimal u32"))
}

pub fn parse_rows(text: &str) -> Result<Vec<Row>, String> {
    let mut rows = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let c: Vec<&str> = line.split_whitespace().collect();
        if c.len() != 8 {
            return Err(format!("line {n}: {} columns, expected 8", c.len()));
        }
        let kind = Kind::parse(c[2]).ok_or_else(|| format!("line {n}: unknown kind `{}`", c[2]))?;
        let v = |k: usize, w: &str| parse_u32(c[k], w, n);
        let row = Row {
            binding: v(0, "binding")?,
            element: v(1, "element")?,
            kind,
            slot: v(3, "slot")?,
            offset: v(4, "offset")?,
            format: v(5, "format")?,
            stride: v(6, "stride")?,
            flags: v(7, "flags")?,
        };
        let bad = |why: &str| Err(format!("line {n}: {why}"));
        match kind {
            Kind::Cbv if row.format != 0 || row.stride != 0 || row.flags != 0 => {
                return bad("a cbv row has format, stride and flags 0");
            }
            Kind::UintSrv | Kind::UintUav if row.stride != 0 || row.flags != 0 => {
                return bad("a typed uint buffer row has stride and flags 0");
            }
            Kind::UintSrv | Kind::UintUav | Kind::TexFloat | Kind::TexUint if row.format == 0 => {
                return bad("the live DXGI format is required");
            }
            Kind::TexFloat | Kind::TexUint if row.stride != 0 || row.flags != 0 => {
                return bad("a texture row has stride and flags 0");
            }
            Kind::Sampler if row.format != 0 || row.stride != 0 || row.flags != 0 => {
                return bad("a sampler row has format, stride and flags 0");
            }
            _ => {}
        }
        rows.push(row);
    }
    if rows.is_empty() {
        return Err("bindings.tsv has no rows".into());
    }
    Ok(rows)
}

pub fn parse_samplers(text: &str) -> Result<Vec<[u32; 4]>, String> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let c: Vec<&str> = line.split_whitespace().collect();
        if c.len() != 4 {
            return Err(format!("samplers.tsv line {}: {} words, expected 4", i + 1, c.len()));
        }
        let mut w = [0u32; 4];
        for (k, s) in c.iter().enumerate() {
            w[k] = parse_u32(s, "sampler word", i + 1)?;
        }
        out.push(w);
    }
    Ok(out)
}

/// Groups the rows by binding: one kind per binding, elements exactly `0..count`.
fn group(rows: &[Row], samplers: usize) -> Result<Vec<Binding>, String> {
    let mut by: BTreeMap<u32, Vec<&Row>> = BTreeMap::new();
    for r in rows {
        by.entry(r.binding).or_default().push(r);
    }
    let mut out = Vec::new();
    for (binding, mut v) in by {
        v.sort_by_key(|r| r.element);
        let kind = v[0].kind;
        for (i, r) in v.iter().enumerate() {
            if r.kind != kind {
                return Err(format!("binding {binding} mixes {kind:?} and {:?}", r.kind));
            }
            if r.element != i as u32 {
                return Err(format!(
                    "binding {binding}: elements are not 0..{} without gaps or repeats",
                    v.len()
                ));
            }
            if kind == Kind::Sampler && r.offset as usize >= samplers {
                return Err(format!(
                    "binding {binding}: sampler index {} but samplers.tsv has {samplers}",
                    r.offset
                ));
            }
        }
        out.push(Binding {
            binding,
            kind,
            count: v.len() as u32,
        });
    }
    Ok(out)
}

impl Bundle {
    /// Loads and validates a bundle directory.
    pub fn load(dir: &Path) -> Result<Bundle, String> {
        let read = |name: &str| std::fs::read(dir.join(name)).map_err(|e| format!("{name}: {e}"));
        let dxbc = read("input.dxbc")?;
        let spv = read("shader.spv")?;
        let tsv = String::from_utf8(read("bindings.tsv")?)
            .map_err(|_| "bindings.tsv is not UTF-8".to_string())?;
        let samplers = match std::fs::read(dir.join("samplers.tsv")) {
            Ok(b) => Some(
                String::from_utf8(b).map_err(|_| "samplers.tsv is not UTF-8".to_string())?,
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("samplers.tsv: {e}")),
        };
        Bundle::from_parts(dxbc, &spv, &tsv, samplers.as_deref())
    }

    pub fn from_parts(
        dxbc: Vec<u8>,
        spv: &[u8],
        tsv: &str,
        samplers: Option<&str>,
    ) -> Result<Bundle, String> {
        if dxbc.is_empty() {
            return Err("input.dxbc is empty".into());
        }
        if spv.len() % 4 != 0 || spv.is_empty() {
            return Err("shader.spv is not a whole number of words".into());
        }
        let words: Vec<u32> = spv
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        let rows = parse_rows(tsv)?;
        let samplers = match samplers {
            Some(t) => parse_samplers(t)?,
            None => Vec::new(),
        };
        let has_sampler_rows = rows.iter().any(|r| r.kind == Kind::Sampler);
        if has_sampler_rows && samplers.is_empty() {
            return Err("sampler rows need samplers.tsv".into());
        }
        let bindings = group(&rows, samplers.len())?;
        let mut module = Module::scan(&words)?;
        module.cross_check(&bindings)?;
        module.precompute_channels(&bindings);
        Ok(Bundle {
            dxbc,
            words,
            rows,
            samplers,
            bindings,
            module,
        })
    }
}

/// What a module variable of set 0 is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Ubo,
    TexelSrv,
    TexelUav,
    /// A sampled 2D image of float (`uint` false) or unsigned integer texels.
    Image2d { uint: bool },
    Sampler,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resource {
    pub class: Class,
    /// Declared elements (None: a runtime array of any length).
    pub count: Option<u32>,
}

#[derive(Debug, Default)]
pub struct Module {
    pub capabilities: Vec<u32>,
    /// `OpMemoryModel`'s memory model operand (1 GLSL450, 3 Vulkan).
    pub memory_model: u32,
    pub entry_name: String,
    pub resources: BTreeMap<u32, Resource>,
    /// The variable id of each binding, the integer constants and the instruction words, for
    /// `consumed_channels`.
    var_ids: BTreeMap<u32, u32>,
    consts: HashMap<u32, u32>,
    words: Vec<u32>,
    /// Scalar type ids of numeric types, by bit width; vector types as (component, count).
    widths: HashMap<u32, u32>,
    vectors: HashMap<u32, (u32, u32)>,
    /// Channels consumed per (binding, element), proven once by `precompute_channels`.
    channels: HashMap<(u32, u32), u8>,
}

#[derive(Clone, Copy)]
enum Ty {
    Int { width: u32, signed: bool },
    Float,
    Image { sampled: u32, dim: u32, arrayed: u32, ms: u32, mode: u32 },
    Sampler,
    Array(u32, u32),
    Runtime(u32),
    Struct,
    Pointer(u32, u32),
    Other,
}

const SC_UNIFORM_CONSTANT: u32 = 0;
const SC_UNIFORM: u32 = 2;
const SC_PUSH_CONSTANT: u32 = 9;
const SC_STORAGE_BUFFER: u32 = 12;
const SC_PHYSICAL_STORAGE: u32 = 5349;

impl Module {
    pub fn scan(w: &[u32]) -> Result<Module, String> {
        if w.len() < 5 || w[0] != 0x0723_0203 {
            return Err("shader.spv is not SPIR-V".into());
        }
        let mut m = Module::default();
        let mut types: HashMap<u32, Ty> = HashMap::new();
        let mut consts: HashMap<u32, u32> = HashMap::new();
        let mut deco: HashMap<u32, (Option<u32>, Option<u32>)> = HashMap::new();
        let mut vars: Vec<(u32, u32, u32)> = Vec::new();
        let mut entries = 0;
        let mut at = 5;
        while at < w.len() {
            let op = w[at] & 0xffff;
            let n = (w[at] >> 16) as usize;
            if n == 0 || at + n > w.len() {
                return Err("shader.spv is truncated".into());
            }
            let a = &w[at + 1..at + n];
            match (op, a.len()) {
                (17, 1) => m.capabilities.push(a[0]),
                (14, 2) => {
                    if a[0] != 0 {
                        return Err(format!("addressing model {} (only Logical)", a[0]));
                    }
                    m.memory_model = a[1];
                }
                (15, _) if a.len() >= 3 => {
                    entries += 1;
                    if a[0] != 5 {
                        return Err(format!("execution model {} (only GLCompute)", a[0]));
                    }
                    let bytes: Vec<u8> = a[2..].iter().flat_map(|x| x.to_le_bytes()).collect();
                    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                    m.entry_name = String::from_utf8_lossy(&bytes[..end]).into_owned();
                }
                (16, _) if a.len() >= 2 && a[1] == 38 => {
                    return Err("LocalSizeId execution mode is not supported".into());
                }
                (71, 3) if a[1] == 34 || a[1] == 33 => {
                    let e = deco.entry(a[0]).or_default();
                    if a[1] == 34 {
                        e.0 = Some(a[2]);
                    } else {
                        e.1 = Some(a[2]);
                    }
                }
                (21, 3) => {
                    types.insert(a[0], Ty::Int { width: a[1], signed: a[2] != 0 });
                    m.widths.insert(a[0], a[1]);
                }
                (22, _) => {
                    types.insert(a[0], Ty::Float);
                    m.widths.insert(a[0], a[1]);
                }
                (23, 3) => {
                    m.vectors.insert(a[0], (a[1], a[2]));
                }
                (25, _) if a.len() >= 8 => {
                    types.insert(
                        a[0],
                        Ty::Image {
                            sampled: a[1],
                            dim: a[2],
                            arrayed: a[4],
                            ms: a[5],
                            mode: a[6],
                        },
                    );
                }
                (26, 1) => {
                    types.insert(a[0], Ty::Sampler);
                }
                (28, 3) => {
                    types.insert(a[0], Ty::Array(a[1], a[2]));
                }
                (29, 2) => {
                    types.insert(a[0], Ty::Runtime(a[1]));
                }
                (30, _) if !a.is_empty() => {
                    types.insert(a[0], Ty::Struct);
                }
                (32, 3) => {
                    types.insert(a[0], Ty::Pointer(a[1], a[2]));
                }
                (27, _) if !a.is_empty() => {
                    types.insert(a[0], Ty::Other);
                }
                (43, 3) => {
                    consts.insert(a[1], a[2]);
                }
                (59, _) if a.len() >= 3 => vars.push((a[0], a[1], a[2])),
                _ => {}
            }
            at += n;
        }
        if entries != 1 {
            return Err(format!("{entries} entry points, expected one"));
        }
        // sampled-type check shared by the image classes
        let uint_of = |id: u32| match types.get(&id) {
            Some(Ty::Int { width: 32, signed: false }) => Some(true),
            Some(Ty::Float) => Some(false),
            _ => None,
        };
        for (ptr_ty, id, sc) in vars {
            if sc == SC_PUSH_CONSTANT {
                return Err("a push constant block (the bundle has no root block)".into());
            }
            if sc == SC_PHYSICAL_STORAGE {
                return Err("a physical storage buffer variable".into());
            }
            if !matches!(sc, SC_UNIFORM_CONSTANT | SC_UNIFORM | SC_STORAGE_BUFFER) {
                continue;
            }
            let (set, binding) = deco.get(&id).copied().unwrap_or_default();
            let (Some(set), Some(binding)) = (set, binding) else {
                return Err(format!("variable %{id} has no set and binding"));
            };
            if set != 0 {
                return Err(format!("binding {binding} is in set {set} (only set 0)"));
            }
            let Some(Ty::Pointer(_, mut t)) = types.get(&ptr_ty).copied() else {
                return Err(format!("variable %{id} has no pointer type"));
            };
            let mut count = Some(1);
            match types.get(&t).copied() {
                Some(Ty::Array(e, len)) => {
                    count = Some(*consts.get(&len).ok_or("an array length that is not a constant")?);
                    t = e;
                }
                Some(Ty::Runtime(e)) => {
                    count = None;
                    t = e;
                }
                _ => {}
            }
            let class = match (sc, types.get(&t).copied()) {
                (SC_UNIFORM, Some(Ty::Struct)) => Class::Ubo,
                (
                    SC_UNIFORM_CONSTANT,
                    Some(Ty::Image { sampled, dim, arrayed, ms, mode }),
                ) => {
                    let _ = mode;
                    let uint = uint_of(sampled);
                    match (dim, arrayed, ms, uint) {
                        (5, 0, 0, Some(true)) if mode == 1 || mode == 2 || mode == 0 => {
                            // sampled operand: 1 sampled, 2 storage
                            match mode {
                                1 => Class::TexelSrv,
                                2 => Class::TexelUav,
                                _ => return Err(format!("binding {binding}: texel buffer with unknown usage")),
                            }
                        }
                        (1, 0, 0, Some(u)) if mode == 1 => Class::Image2d { uint: u },
                        _ => {
                            return Err(format!(
                                "binding {binding}: image dim {dim}, arrayed {arrayed}, ms {ms} is not supported"
                            ));
                        }
                    }
                }
                (SC_UNIFORM_CONSTANT, Some(Ty::Sampler)) => Class::Sampler,
                _ => return Err(format!("binding {binding}: an unsupported descriptor type")),
            };
            if m.resources.insert(binding, Resource { class, count }).is_some() {
                return Err(format!("binding {binding} is declared twice"));
            }
            m.var_ids.insert(binding, id);
        }
        m.consts = consts;
        m.words = w.to_vec();
        Ok(m)
    }

    /// Proves, once, the consumed channels of every element of every uint texture binding
    /// (`Bundle::from_parts`); the instruction words are dropped afterwards.
    fn precompute_channels(&mut self, bindings: &[Binding]) {
        for b in bindings.iter().filter(|b| b.kind == Kind::TexUint) {
            for e in 0..b.count {
                let mask = self.analyze_channels(b.binding, e);
                self.channels.insert((b.binding, e), mask);
            }
        }
        self.words = Vec::new();
    }

    /// The channels (bit c: component c) of element `element` of texture binding `binding`
    /// the program can read, as `precompute_channels` proved: all four for anything not
    /// proven. No scan happens here.
    pub fn consumed_channels(&self, binding: u32, element: u32) -> u8 {
        self.channels.get(&(binding, element)).copied().unwrap_or(0xf)
    }

    /// Whether type `ty` is a four-component vector of 32-bit scalars.
    fn is_vec4_32(&self, ty: u32) -> bool {
        self.vectors
            .get(&ty)
            .is_some_and(|(c, n)| *n == 4 && self.widths.get(c) == Some(&32))
    }

    /// The components (bit c: component c) of the texels an image array element `element` of
    /// `binding` can deliver to the program: `OpAccessChain` of the variable with that constant
    /// index, `OpLoad`, `OpImageFetch`, then only `OpCompositeExtract` of one component,
    /// through any chain of `OpBitcast`, every fetch and bitcast result being a four-component
    /// vector of 32-bit scalars and every extracted scalar 32 bits wide (a bitcast that
    /// changes the lane width would make one lane read several channels). Anything else, an index that is not a constant, a
    /// use of the variable or the image outside this shape, or a chain deeper than 8, is not
    /// understood and answers all four: a caller may rely on a clear bit only when this has
    /// proven that component is never read.
    fn analyze_channels(&self, binding: u32, element: u32) -> u8 {
        const ALL: u8 = 0xf;
        let Some(&var) = self.var_ids.get(&binding) else {
            return ALL;
        };
        let ins: Vec<(u32, &[u32])> = {
            let mut v = Vec::new();
            let mut at = 5;
            while at < self.words.len() {
                let n = (self.words[at] >> 16) as usize;
                if n == 0 || at + n > self.words.len() {
                    return ALL;
                }
                v.push((self.words[at] & 0xffff, &self.words[at + 1..at + n]));
                at += n;
            }
            v
        };
        // only function bodies use a variable's value: the declarations before the first
        // OpFunction mention ids in many roles (and numbers equal to ids), so they are skipped
        // (the variable's own declaration and decorations are checked by `scan`)
        let Some(body) = ins.iter().position(|(op, _)| *op == 54) else {
            return ALL;
        };
        let ins = ins[body..].to_vec();
        // instructions that name an id without consuming a value
        let inert = |op: u32| matches!(op, 5 | 6 | 71 | 72 | 330 | 331);
        let mentions = |a: &[u32], id: u32| a.contains(&id);
        // 1. every use of the variable must be an access chain by a constant index
        let mut chains: Vec<u32> = Vec::new();
        for (op, a) in &ins {
            if inert(*op) || !mentions(a, var) {
                continue;
            }
            // OpEntryPoint lists the variable as an interface
            if *op == 15 {
                continue;
            }
            // OpVariable defines it (result id a[1])
            if *op == 59 && a.len() >= 2 && a[1] == var {
                continue;
            }
            let constant = *op == 65 && a.len() == 4 && a[2] == var;
            match (constant, a.get(3).and_then(|i| self.consts.get(i))) {
                (true, Some(&i)) => {
                    if i == element {
                        chains.push(a[1]);
                    }
                }
                _ => return ALL,
            }
        }
        // 2. the loaded images: only OpLoad of the chain
        let mut images: Vec<u32> = Vec::new();
        for (op, a) in &ins {
            if inert(*op) || !chains.iter().any(|&c| mentions(a, c)) {
                continue;
            }
            if *op == 65 && chains.contains(&a[1]) {
                continue;
            }
            if *op == 61 && a.len() >= 3 && chains.contains(&a[2]) {
                images.push(a[1]);
            } else {
                return ALL;
            }
        }
        // 3. the fetched texels and what reads them
        let mut mask = 0u8;
        let mut values: Vec<(u32, u32)> = Vec::new(); // (id, depth)
        for (op, a) in &ins {
            if inert(*op) || !images.iter().any(|&i| mentions(a, i)) {
                continue;
            }
            if *op == 61 && images.contains(&a[1]) {
                continue;
            }
            // OpImageFetch: result type, result, image, coordinate, ...
            if *op == 95
                && a.len() >= 4
                && images.contains(&a[2])
                && !a[3..].iter().any(|x| images.contains(x))
                && self.is_vec4_32(a[0])
            {
                values.push((a[1], 0));
            } else {
                return ALL;
            }
        }
        while let Some((id, depth)) = values.pop() {
            if depth > 8 {
                return ALL;
            }
            for (op, a) in &ins {
                if inert(*op) || !mentions(a, id) {
                    continue;
                }
                // the instruction that defines the value
                if matches!(*op, 95 | 81 | 124) && a.len() >= 2 && a[1] == id {
                    continue;
                }
                match *op {
                    // OpCompositeExtract: type, result, composite, one literal index
                    81 if a.len() == 4
                        && a[2] == id
                        && a[3] < 4
                        && self.widths.get(&a[0]) == Some(&32) =>
                    {
                        mask |= 1 << a[3]
                    }
                    // OpBitcast: type, result, operand
                    124 if a.len() == 3 && a[2] == id && self.is_vec4_32(a[0]) => {
                        values.push((a[1], depth + 1))
                    }
                    _ => return ALL,
                }
            }
        }
        mask
    }

    /// Every module resource has rows of the matching kind, and no row names an absent binding.
    pub fn cross_check(&self, bindings: &[Binding]) -> Result<(), String> {
        for b in bindings {
            let Some(r) = self.resources.get(&b.binding) else {
                return Err(format!("binding {} is not in the module", b.binding));
            };
            let ok = matches!(
                (b.kind, r.class),
                (Kind::Cbv, Class::Ubo)
                    | (Kind::RawSrv | Kind::UintSrv, Class::TexelSrv)
                    | (Kind::RawUav | Kind::UintUav, Class::TexelUav)
                    | (Kind::TexFloat, Class::Image2d { uint: false })
                    | (Kind::TexUint, Class::Image2d { uint: true })
                    | (Kind::Sampler, Class::Sampler)
            );
            if !ok {
                return Err(format!(
                    "binding {}: rows are {:?} but the module declares {:?}",
                    b.binding, b.kind, r.class
                ));
            }
            if r.count.is_some_and(|n| b.count > n) {
                return Err(format!(
                    "binding {}: {} rows for an array of {}",
                    b.binding,
                    b.count,
                    r.count.unwrap()
                ));
            }
        }
        for k in self.resources.keys() {
            if !bindings.iter().any(|b| b.binding == *k) {
                return Err(format!("module binding {k} has no rows"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "# c\n0 0 cbv 1 256 0 0 0\n0 1 cbv 0 3936 0 0 0\n1 0 rawsrv 1 32 39 0 1\n\
        2 0 texfloat 0 2752 21 0 0\n3 0 uintsrv 0 384 42 0 0\n4 0 uintuav 1 192 42 0 0\n\
        5 0 rawuav 1 160 0 12 0\n7 0 sampler 0 0 0 0 0\n9 0 texuint 1 64 42 0 0\n";

    #[test]
    fn rows_parse_and_group() {
        let rows = parse_rows(GOOD).unwrap();
        assert_eq!(rows.len(), 9);
        let g = group(&rows, 1).unwrap();
        assert_eq!(g[0], Binding { binding: 0, kind: Kind::Cbv, count: 2 });
        assert_eq!(g.len(), 8);
    }

    #[test]
    fn malformed_rows_are_refused() {
        for bad in [
            "0 0 cbv 1 256 0 0",
            "0 0 cbv 1 256 0 0 0 0",
            "0 0 nope 1 256 0 0 0",
            "0 0 cbv 1 256 -1 0 0",
            "0 0 cbv 1 256 42 0 0",
            "0 0 uintsrv 1 256 0 0 0",
            "0 0 uintsrv 1 256 42 4 0",
            "0 0 texfloat 1 256 28 0 1",
            "0 0 sampler 0 0 28 0 0",
            "",
        ] {
            assert!(parse_rows(bad).is_err(), "{bad}");
        }
        let gap = parse_rows("0 0 cbv 1 0 0 0 0\n0 2 cbv 1 32 0 0 0").unwrap();
        assert!(group(&gap, 0).is_err());
        let dup = parse_rows("0 0 cbv 1 0 0 0 0\n0 0 cbv 1 32 0 0 0").unwrap();
        assert!(group(&dup, 0).is_err());
        let mixed = parse_rows("0 0 cbv 1 0 0 0 0\n0 1 rawsrv 1 32 39 0 0").unwrap();
        assert!(group(&mixed, 0).is_err());
        let s = parse_rows("0 0 sampler 0 2 0 0 0").unwrap();
        assert!(group(&s, 2).is_err());
        assert!(group(&s, 3).is_ok());
    }

    #[test]
    fn sampler_lines_are_four_words() {
        assert_eq!(parse_samplers("1 2 3 4\n\n5 6 7 8").unwrap().len(), 2);
        assert!(parse_samplers("1 2 3").is_err());
        assert!(parse_samplers("1 2 3 x").is_err());
    }

    fn ins(op: u32, a: &[u32]) -> Vec<u32> {
        let mut v = vec![(a.len() as u32 + 1) << 16 | op];
        v.extend_from_slice(a);
        v
    }

    /// A module of one function over binding 9 (variable %5, constant %6 = 1), the body
    /// after the access chain being `rest`.
    fn probe(index: u32, rest: &[Vec<u32>]) -> Module {
        let mut words = vec![0x0723_0203, 0x10600, 0, 100, 0];
        words.extend(ins(54, &[1, 2, 0, 3]));
        words.extend(ins(65, &[7, 10, 5, index]));
        words.extend(ins(61, &[8, 11, 10]));
        for r in rest {
            words.extend(r);
        }
        let mut m = Module::default();
        m.var_ids.insert(9, 5);
        m.consts.insert(6, 1);
        m.words = words;
        // %20 u32, %21 f32, %22 u64, %9 and %23 vec4<32-bit>, %24 vec2<u64>
        m.widths.extend([(20, 32), (21, 32), (22, 64)]);
        m.vectors.extend([(9, (20, 4)), (23, (21, 4)), (24, (22, 2))]);
        m
    }

    #[test]
    fn consumed_channels_are_proven_or_all() {
        let fetch = ins(95, &[9, 13, 11, 12]);
        // fetch, bitcast, extract of component 1 (a literal that equals no id here)
        let ok = probe(
            6,
            &[fetch.clone(), ins(124, &[23, 14, 13]), ins(81, &[21, 16, 14, 1])],
        );
        assert_eq!(ok.analyze_channels(9, 1), 0b0010);
        // another element of the array is not this chain: nothing of it is read
        assert_eq!(ok.analyze_channels(9, 0), 0);
        // two extracts
        let two = probe(
            6,
            &[fetch.clone(), ins(81, &[20, 16, 13, 0]), ins(81, &[20, 17, 13, 3])],
        );
        assert_eq!(two.analyze_channels(9, 1), 0b1001);
        // the whole texel stored, shuffled or passed on, or the image used another way
        for rest in [
            vec![fetch.clone(), ins(62, &[30, 13])],
            vec![fetch.clone(), ins(79, &[9, 14, 13, 13, 0, 1])],
            vec![fetch.clone(), ins(81, &[15, 16, 13, 1, 0])],
            vec![ins(98, &[9, 14, 11])],
            // a width-changing bitcast (vec4<u32> to vec2<u64>), extracted once
            vec![fetch.clone(), ins(124, &[24, 14, 13]), ins(81, &[22, 16, 14, 0])],
            // a scalar bitcast result, a fetch of an unknown type, a 64-bit extract
            vec![fetch.clone(), ins(124, &[21, 14, 13])],
            vec![ins(95, &[77, 13, 11, 12]), ins(81, &[20, 16, 13, 1])],
            vec![fetch.clone(), ins(81, &[22, 16, 13, 1])],
        ] {
            assert_eq!(probe(6, &rest).analyze_channels(9, 1), 0xf);
        }
        // an index that is not a constant, and a binding the module lacks
        assert_eq!(probe(40, &[fetch]).analyze_channels(9, 1), 0xf);
        assert_eq!(ok.analyze_channels(3, 1), 0xf);
    }

    /// The real bundle, when the environment names one (the offline generator's output).
    #[test]
    fn a_real_bundle_loads_when_given() {
        let Some(dir) = std::env::var_os("NATIV64_TEST_DXIL_BUNDLE") else {
            return;
        };
        let b = Bundle::load(Path::new(&dir)).unwrap();
        assert_eq!(b.rows.len(), 31);
        assert_eq!(b.samplers.len(), 2);
        assert_eq!(b.module.entry_name, "main");
        // binding 9: element 1 reads only channel 1 of its fetches, element 0 and 2 others
        assert_eq!(b.module.consumed_channels(9, 1), 0b0010);
        assert_eq!(b.module.consumed_channels(9, 0) & 0b0010, 0);
        // proven at load, not per dispatch
        assert!(b.module.words.is_empty());
        // a binding the module does not have, and a dynamic or unknown use, claim everything
        assert_eq!(b.module.consumed_channels(99, 0), 0xf);
    }
}
