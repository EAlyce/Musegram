#!/usr/bin/env python3
"""TL schema parser + Blood code generator for Musegram (stage 2).

Schema data source (data only, no code copied): schema/api.tl +
schema/mtproto.tl pinned in this repo; see schema/PROVENANCE.md
(BlindMaster24/bloodmt schema snapshot: tdesktop layer 237 base +
TDLib layer 238 delta, i.e. Telegram API layer 238).

Roots are the 41 raw RPCs the Rust Musegram invokes
(functions::<ns>::<Name> call surface), plus updates.getDifference,
help.getConfig and help.getNearestDc. The generator computes the
transitive closure over request fields and return types and emits
type-safe Blood structs/enums with encode/decode for every constructor
in the closure.

Usage: python3 tools/tl_codegen.py [--check]
  default: rewrite tl_gen.blood next to this package root
  --check: fail if tl_gen.blood is stale
"""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCHEMA_FILES = [ROOT / "schema" / "api.tl", ROOT / "schema" / "mtproto.tl"]
OUT = ROOT / "tl_gen.blood"

# 41 raw RPCs invoked by Rust Musegram 1.1.1 (grep of
# functions::<ns>::<Name> over src/), as TL method names.
ROOT_METHODS_41 = [
    "account.createTheme", "account.getTheme", "account.reportPeer",
    "account.updateNotifySettings", "account.updateProfile",
    "account.uploadTheme", "account.uploadWallPaper",
    "channels.deleteParticipantHistory", "channels.editBanned",
    "channels.getAdminedPublicChannels", "channels.getChannels",
    "channels.getFullChannel", "channels.getParticipant",
    "channels.getParticipants", "channels.getSendAs",
    "contacts.block", "contacts.getBlocked", "contacts.resolveUsername",
    "contacts.unblock",
    "folders.editPeerFolders",
    "messages.checkChatInvite", "messages.deleteChatUser",
    "messages.deleteHistory", "messages.deleteMessages",
    "messages.editChatAdmin", "messages.forwardMessages",
    "messages.getBotCallbackAnswer", "messages.getChats",
    "messages.getDialogs", "messages.getFullChat", "messages.getHistory",
    "messages.getStickerSet", "messages.reportSpam", "messages.search",
    "messages.sendReaction", "messages.updatePinnedMessage",
    "stickers.createStickerSet",
    "updates.getState",
    "upload.getFile",
    "users.getFullUser", "users.getUsers",
]
EXTRA_ROOTS = ["updates.getDifference", "help.getConfig", "help.getNearestDc"]
# Login roots (stage 2 login batch): phone-code flow + SRP 2FA.
LOGIN_ROOTS = [
    "auth.sendCode", "auth.signIn", "auth.signUp", "auth.checkPassword",
    "auth.resendCode", "auth.cancelCode", "account.getPassword",
]
# Media + multi-DC roots (stage 2 media batch): chunked upload,
# CDN download, authorization copy between DCs, temp-key binding.
MEDIA_ROOTS = [
    "upload.saveFilePart", "upload.saveBigFilePart",
    "upload.getCdnFile", "upload.reuploadCdnFile",
    "upload.getCdnFileHashes", "upload.getFileHashes",
    "auth.exportAuthorization", "auth.importAuthorization",
    "auth.bindTempAuthKey", "help.getCdnConfig",
]
# Executor roots (stage 2 main-process integration): the SendOp
# executor's send/edit/media/read/inline surface. Rust reached these
# through grammers high-level calls, so they were not in the 41 raw
# RPCs; the Blood executor invokes them directly.
EXECUTOR_ROOTS = [
    "messages.sendMessage", "messages.editMessage",
    "messages.sendMedia", "messages.uploadMedia",
    "messages.readHistory", "channels.readHistory",
    "channels.deleteMessages",
    "messages.getInlineBotResults", "messages.sendInlineBotResult",
    "account.updateStatus",
]
# Extra constructor roots needed by the RPC/updates/transport layers.
EXTRA_CTORS = [
    "rpc_error", "bind_auth_key_inner", "p_q_inner_data_temp_dc",
    "msgs_state_req", "msgs_state_info", "msgs_all_info",
    "msg_resend_req", "ping_delay_disconnect",
]

PRIMITIVES = {"int", "long", "double", "string", "bytes", "int128", "int256"}
BLOOD_KEYWORDS = {
    "type", "match", "ref", "move", "mut", "priv", "pub", "fn", "struct",
    "enum", "trait", "impl", "namespace", "needs", "fails", "provide",
    "defer", "errdefer", "loop", "for", "in", "if", "else", "return",
    "break", "continue", "true", "false", "self", "where", "requires",
    "ensures", "linear", "view", "extern", "service", "test", "let",
    "catch", "try", "fail", "is", "region", "recur", "layer", "assert",
}


class Field:
    __slots__ = ("name", "type", "cond")  # cond: (flags_name, bit) or None

    def __init__(self, name, type_, cond):
        self.name, self.type, self.cond = name, type_, cond


class Ctor:
    __slots__ = ("name", "cid", "fields", "result", "is_function", "generic")

    def __init__(self, name, cid, fields, result, is_function, generic):
        self.name, self.cid, self.fields = name, cid, fields
        self.result, self.is_function, self.generic = result, is_function, generic


def parse_schema():
    ctors = {}
    for path in SCHEMA_FILES:
        section = "types"
        for raw in path.read_text().splitlines():
            line = raw.strip()
            if not line or line.startswith("//"):
                continue
            if line == "---types---":
                section = "types"
                continue
            if line == "---functions---":
                section = "functions"
                continue
            if not line.endswith(";"):
                raise ValueError(f"{path}: unterminated line: {line}")
            line = line[:-1].strip()
            lhs, _, result = line.partition(" = ")
            result = result.strip()
            tokens = lhs.split()
            head = tokens[0]
            name, _, cid_hex = head.partition("#")
            cid = int(cid_hex, 16) if cid_hex else None
            generic = any(t.startswith("{") for t in tokens[1:])
            fields = []
            for tok in tokens[1:]:
                if tok.startswith("{") or tok in ("#", "[") or tok.endswith("]"):
                    continue
                fname, _, ftype = tok.partition(":")
                cond = None
                m = re.match(r"^(flags2?)\.(\d+)\?(.+)$", ftype)
                if m:
                    cond = (m.group(1), int(m.group(2)))
                    ftype = m.group(3)
                fields.append(Field(fname, ftype, cond))
            if name in ctors:
                prev = ctors[name]
                if (prev.cid == cid or cid is None or prev.cid is None) and prev.result == result:
                    continue  # e.g. vector defined in both schema files
                raise ValueError(f"duplicate constructor {name}")
            ctors[name] = Ctor(name, cid, fields, result,
                               section == "functions", generic)
    return ctors


def type_refs(t):
    """Yield (kind, name): kind in prim/bool/true/boxed/bare/vector."""
    if t in PRIMITIVES:
        yield ("prim", t)
    elif t == "Bool":
        yield ("bool", t)
    elif t == "true" or t == "True":
        yield ("true", t)
    elif t.startswith("Vector<") and t.endswith(">"):
        inner = t[7:-1]
        for k, n in type_refs(inner):
            yield ("vec_" + k, n)
    elif t.startswith("vector<") and t.endswith(">"):
        inner = t[7:-1]
        for k, n in type_refs(inner):
            yield ("barevec_" + k, n)
    elif t[0].isupper() or "." in t and t.split(".")[-1][0].isupper():
        yield ("boxed", t)
    else:
        yield ("bare", t)


def closure(ctors):
    by_result = {}
    for c in ctors.values():
        if not c.is_function:
            by_result.setdefault(c.result, []).append(c)
    wanted_ctors = set()
    wanted_types = set()
    work = []

    def want_type(t):
        for kind, name in type_refs(t):
            base = kind.replace("vec_", "").replace("barevec_", "")
            if base == "boxed" and name not in wanted_types:
                wanted_types.add(name)
                for c in by_result.get(name, []):
                    want_ctor(c.name)
            elif base == "bare":
                want_ctor(name)

    def want_ctor(name):
        if name in wanted_ctors:
            return
        if name not in ctors:
            raise KeyError(f"unknown constructor {name}")
        wanted_ctors.add(name)
        work.append(ctors[name])

    for m in ROOT_METHODS_41 + EXTRA_ROOTS + LOGIN_ROOTS + MEDIA_ROOTS + EXECUTOR_ROOTS + EXTRA_CTORS:
        want_ctor(m)
    while work:
        c = work.pop()
        for f in c.fields:
            if f.type == "#":
                continue
            want_type(f.type)
        if c.is_function:
            want_type(c.result)
    # Types whose every constructor is wanted (for enum emission).
    types = {}
    for t in wanted_types:
        types[t] = sorted(by_result.get(t, []), key=lambda c: c.name)
        missing = [c.name for c in types[t] if c.name not in wanted_ctors]
        if missing:
            raise AssertionError(f"type {t} partially wanted: {missing}")
    return wanted_ctors, types


# ---------- naming ----------

def pascal(name):
    parts = re.split(r"[._]", name)
    out = ""
    for p in parts:
        if not p:
            continue
        out += p[0].upper() + p[1:]
    return out


def struct_name(ctor):
    if ctor.is_function:
        return "TlFn" + pascal(ctor.name)
    return "Tl" + pascal(ctor.name)


def enum_name(tl_type):
    return "Tl" + pascal(tl_type) + "Enum"


def fn_suffix(name):
    s = re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "_", name)
    s = re.sub(r"(?<=[A-Z])(?=[A-Z][a-z])", "_", s)
    return re.sub(r"[^a-zA-Z0-9]+", "_", s).lower().strip("_")


def field_name(name):
    return name + "_" if name in BLOOD_KEYWORDS else name


# ---------- Blood type mapping ----------

def blood_type(t, boxed_types, scc_box):
    """scc_box: set of (ctor_name, field_name) needing Box indirection,
    decided by caller; here t is the raw TL type."""
    if t == "int":
        return "i32"
    if t == "long":
        return "i64"
    if t == "double":
        return "f64"
    if t == "string":
        return "str"
    if t in ("bytes", "int128", "int256"):
        return "Vec<u8>"
    if t == "Bool" or t in ("true", "True"):
        return "bool"
    if t.startswith("Vector<"):
        return f"Vec<{blood_type(t[7:-1], boxed_types, scc_box)}>"
    if t.startswith("vector<"):
        return f"Vec<{blood_type(t[7:-1], boxed_types, scc_box)}>"
    if t in boxed_types:
        return enum_name(t)
    return "Tl" + pascal(t)  # bare constructor struct


def default_value(t):
    if t in ("int", "long"):
        return "0i32" if t == "int" else "0i64"
    if t == "double":
        return "0.0"
    if t == "string":
        return '""'
    if t in ("bytes", "int128", "int256"):
        return "[]"
    if t == "Bool" or t in ("true", "True"):
        return "false"
    if t.startswith("Vector<") or t.startswith("vector<"):
        return "[]"
    return None  # nested boxed/bare: required in struct literal


def scc_box_fields(wanted, ctors, types):
    """Fields whose inline type would make the struct/enum graph cyclic.
    Graph nodes: ctor structs and type enums. Edge struct->enum/struct
    for direct (non-Vec) fields; enum->struct for variants. A field
    edge inside one SCC gets Box<> (Vec fields are already indirect).
    Option<> does not break the cycle, so conditional fields count."""
    edges = {}
    field_edges = []  # (ctor_name, field_name, target_node)

    def node_ctor(n):
        return ("ctor", n)

    def node_type(t):
        return ("type", t)

    for name in wanted:
        c = ctors[name]
        src = node_ctor(name)
        edges.setdefault(src, set())
        for f in c.fields:
            if f.type == "#":
                continue
            for kind, ref in type_refs(f.type):
                if kind == "boxed":
                    tgt = node_type(ref)
                elif kind == "bare":
                    tgt = node_ctor(ref)
                else:
                    continue
                edges[src].add(tgt)
                field_edges.append((name, f.name, tgt))
    for t, members in types.items():
        src = node_type(t)
        edges.setdefault(src, set())
        for c in members:
            edges[src].add(node_ctor(c.name))

    # Tarjan SCC (iterative).
    index, low, on_stack, stack, sccs = {}, {}, set(), [], []
    counter = [0]

    def strongconnect(root):
        work = [(root, iter(sorted(edges.get(root, ()), key=str)))]
        index[root] = low[root] = counter[0]
        counter[0] += 1
        stack.append(root)
        on_stack.add(root)
        while work:
            node, it = work[-1]
            advanced = False
            for nxt in it:
                if nxt not in index:
                    index[nxt] = low[nxt] = counter[0]
                    counter[0] += 1
                    stack.append(nxt)
                    on_stack.add(nxt)
                    work.append((nxt, iter(sorted(edges.get(nxt, ()), key=str))))
                    advanced = True
                    break
                elif nxt in on_stack:
                    low[node] = min(low[node], index[nxt])
            if advanced:
                continue
            work.pop()
            if work:
                parent = work[-1][0]
                low[parent] = min(low[parent], low[node])
            if low[node] == index[node]:
                comp = []
                while True:
                    w = stack.pop()
                    on_stack.discard(w)
                    comp.append(w)
                    if w == node:
                        break
                sccs.append(comp)

    for n in list(edges):
        if n not in index:
            strongconnect(n)
    comp_id = {}
    for i, comp in enumerate(sccs):
        for n in comp:
            comp_id[n] = i
    boxed = set()
    for ctor_name, fname, tgt in field_edges:
        if comp_id[node_ctor(ctor_name)] == comp_id[tgt]:
            boxed.add((ctor_name, fname))
    return boxed


# ---------- code emission ----------

class Gen:
    def __init__(self, ctors, wanted, types):
        self.ctors = ctors
        self.wanted = wanted
        self.types = types
        self.boxed = scc_box_fields(wanted, ctors, types)
        self.lines = []
        # Boxed types appearing in a shared-bit conditional group need a
        # default value so the encoder can fill a missing sibling field
        # (shared bit = all group fields present on the wire together).
        self.default_types = set()
        for name in wanted:
            groups = {}
            for f in ctors[name].fields:
                if f.cond:
                    groups.setdefault(f.cond, []).append(f)
            for fs in groups.values():
                if len(fs) > 1:
                    for f in fs:
                        if f.type in types:
                            self.default_types.add(f.type)

    def emit(self, s=""):
        self.lines.append(s)

    def field_blood_type(self, ctor, f):
        t = blood_type(f.type, self.types, self.boxed)
        if (ctor.name, f.name) in self.boxed:
            t = f"Box<{t}>"
        if f.cond and f.type not in ("true", "True"):
            t = f"Option<{t}>"
        return t

    # --- encode expression for a value expression `expr` of TL type t
    def enc_stmts(self, t, expr, indent, boxed_field=False):
        pad = " " * indent
        if boxed_field:
            expr = f"{expr}.view()"
        if t == "int":
            return [f"{pad}tl_wr_i32(mut w, {expr})"]
        if t == "long":
            return [f"{pad}tl_wr_i64(mut w, {expr})"]
        if t == "double":
            return [f"{pad}tl_wr_f64(mut w, {expr})"]
        if t == "string":
            return [f"{pad}tl_wr_string(mut w, {expr})"]
        if t == "bytes":
            return [f"{pad}tl_wr_bytes(mut w, {expr})"]
        if t in ("int128", "int256"):
            n = 16 if t == "int128" else 32
            return [f"{pad}tl_wr_raw_fixed(mut w, {expr}, {n}u64)"]
        if t == "Bool":
            return [f"{pad}tl_wr_bool(mut w, {expr})"]
        if t in ("true", "True"):
            return []  # presence is the flag bit
        if t.startswith("Vector<") or t.startswith("vector<"):
            bare = t.startswith("vector<")
            inner = t[7:-1]
            out = []
            if not bare:
                out.append(f"{pad}w.push_u32_le(481674261u32)")
            out.append(f"{pad}w.push_u32_le({expr}.len().to_u32())")
            out.append(f"{pad}for i in 0..{expr}.len() {{")
            out += self.enc_stmts(inner, f"{expr}[i]", indent + 4)
            out.append(f"{pad}}}")
            return out
        if t in self.types:
            return [f"{pad}tl_enc_{fn_suffix(t)}_enum({expr}, mut w)"]
        # bare constructor: fields only, no ctor id
        return [f"{pad}tl_enc_{fn_suffix(t)}_fields({expr}, mut w)"]

    def enc_default_stmts(self, t, indent):
        pad = " " * indent
        if t.startswith("Vector<"):
            return [f"{pad}tl_wr_empty_vector(mut w)"]
        if t.startswith("vector<"):
            return [f"{pad}w.push_u32_le(0u32)"]
        if t in self.types:
            return [f"{pad}tl_enc_{fn_suffix(t)}_enum(tl_default_{fn_suffix(t)}_enum(), mut w)"]
        dv = default_value(t)
        assert dv is not None, f"no default for shared-bit field type {t}"
        return self.enc_stmts(t, dv, indent)

    def dec_expr(self, t, boxed_field=False):
        if t == "int":
            e = "tl_rd_i32(mut r)?"
        elif t == "long":
            e = "tl_rd_i64(mut r)?"
        elif t == "double":
            e = "tl_rd_f64(mut r)?"
        elif t == "string":
            e = "tl_rd_string(mut r)?"
        elif t == "bytes":
            e = "tl_rd_bytes(mut r)?"
        elif t in ("int128", "int256"):
            e = f"tl_rd_raw(mut r, {16 if t == 'int128' else 32}u64)?"
        elif t == "Bool":
            e = "tl_rd_bool(mut r)?"
        elif t in ("true", "True"):
            e = "true"
        elif t.startswith("Vector<") or t.startswith("vector<"):
            bare = t.startswith("vector<")
            inner = t[7:-1]
            helper = self.vec_dec_helper(inner, bare)
            e = f"{helper}(mut r)?"
        elif t in self.types:
            e = f"tl_dec_{fn_suffix(t)}_enum(mut r)?"
        else:
            e = f"tl_dec_{fn_suffix(t)}_fields(mut r)?"
        if boxed_field:
            e = f"Box.new(move {e})" if "?" not in e else f"Box.new({e})"
        return e

    def vec_dec_helper(self, inner, bare):
        # One helper per (element type, bare) pair, emitted once.
        key = (inner, bare)
        if key not in self.vec_helpers:
            self.vec_helpers[key] = f"tl_dec_vec_{len(self.vec_helpers)}_{fn_suffix(inner) if inner not in PRIMITIVES else inner}" + ("_bare" if bare else "")
        return self.vec_helpers[key]

    def gen_ctor(self, c):
        sname = struct_name(c)
        real_fields = [f for f in c.fields if f.type != "#"]
        self.emit(f"// {c.name}#{c.cid:08x} = {c.result}" if c.cid is not None
                  else f"// {c.name} = {c.result}")
        self.emit(f"pub struct {sname} {{")
        for f in real_fields:
            bt = self.field_blood_type(c, f)
            dv = None
            if f.cond and f.type not in ("true", "True"):
                dv = ".None"
            elif f.cond:
                dv = "false"
            else:
                dv = default_value(f.type)
            if dv is not None:
                self.emit(f"    {field_name(f.name)}: {bt} = {dv}")
            else:
                self.emit(f"    {field_name(f.name)}: {bt}")
        self.emit("}")
        self.emit()
        # encode fields (bare) + with ctor
        suffix = fn_suffix(c.name)
        self.emit(f"pub fn tl_enc_{suffix}_fields(v: {sname}, mut w: std.bytes.Bytes) {{")
        # flags computation
        for flags_name in ("flags", "flags2"):
            cond_fields = [f for f in c.fields if f.cond and f.cond[0] == flags_name]
            if any(f.name == flags_name and f.type == "#" for f in c.fields):
                self.emit(f"    let {flags_name}_v: u32 = 0u32")
                seen_bits = {}
                for f in cond_fields:
                    bit = f.cond[1]
                    fname = field_name(f.name)
                    if f.type in ("true", "True"):
                        test = f"v.{fname}"
                    else:
                        test = f"v.{fname} is .Some(_)"
                    if bit in seen_bits:
                        seen_bits[bit].append(test)
                    else:
                        seen_bits[bit] = [test]
                for bit in sorted(seen_bits):
                    test = " || ".join(seen_bits[bit])
                    self.emit(f"    if {test} {{ {flags_name}_v = {flags_name}_v | {1 << bit}u32 }}")
        for f in c.fields:
            if f.type == "#":
                self.emit(f"    w.push_u32_le({f.name}_v)")
                continue
            fname = field_name(f.name)
            boxed = (c.name, f.name) in self.boxed
            if f.cond and f.type in ("true", "True"):
                continue
            if f.cond:
                self.emit(f"    if v.{fname} is .Some(x) {{")
                self.lines += self.enc_stmts(f.type, "x", 8, boxed)
                siblings = [g for g in c.fields
                            if g.cond == f.cond and g.name != f.name]
                if siblings:
                    tests = []
                    for g in siblings:
                        if g.type in ("true", "True"):
                            tests.append(f"v.{field_name(g.name)}")
                        else:
                            tests.append(f"v.{field_name(g.name)} is .Some(_)")
                    self.emit(f"    }} else if {' || '.join(tests)} {{")
                    self.lines += self.enc_default_stmts(f.type, 8)
                self.emit("    }")
            else:
                self.lines += self.enc_stmts(f.type, f"v.{fname}", 4, boxed)
        self.emit("}")
        if c.cid is not None:
            self.emit(f"pub fn tl_enc_{suffix}(v: {sname}, mut w: std.bytes.Bytes) {{")
            self.emit(f"    w.push_u32_le({c.cid}u32)")
            self.emit(f"    tl_enc_{suffix}_fields(v, mut w)")
            self.emit("}")
            self.emit(f"pub fn tl_{suffix}_ctor_id() -> u32 {{ {c.cid}u32 }}")
        # decode fields (bare)
        self.emit(f"pub fn tl_dec_{suffix}_fields(mut r: TlReader) -> {sname} fails {{ TlBad }} {{")
        declared_flags = set()
        for f in c.fields:
            if f.type == "#":
                self.emit(f"    let {f.name}_v = tl_rd_u32(mut r)?")
                declared_flags.add(f.name)
                continue
            fname = field_name(f.name)
            boxed = (c.name, f.name) in self.boxed
            bt = self.field_blood_type(c, f)
            if f.cond:
                assert f.cond[0] in declared_flags, f"{c.name}.{f.name} cond before flags decl"
                bit = 1 << f.cond[1]
                if f.type in ("true", "True"):
                    self.emit(f"    let f_{fname}: bool = ({f.cond[0]}_v & {bit}u32) != 0u32")
                else:
                    self.emit(f"    let f_{fname}: {bt} = .None")
                    self.emit(f"    if ({f.cond[0]}_v & {bit}u32) != 0u32 {{")
                    self.emit(f"        f_{fname} = .Some({self.dec_expr(f.type, boxed)})")
                    self.emit("    }")
            else:
                self.emit(f"    let f_{fname}: {bt} = {self.dec_expr(f.type, boxed)}")
        assigns = ", ".join(f"{field_name(f.name)}: f_{field_name(f.name)}" for f in real_fields)
        self.emit(f"    {sname} {{ {assigns} }}" if assigns else f"    {sname} {{}}")
        self.emit("}")
        self.emit()

    def gen_enum(self, tl_type, members):
        ename = enum_name(tl_type)
        suffix = fn_suffix(tl_type)
        self.emit(f"// type {tl_type}: {len(members)} constructors")
        self.emit(f"pub enum {ename} {{")
        variant_of = {}
        used = set()
        for c in members:
            v = pascal(c.name.split(".")[-1])
            if v in used:
                v = pascal(c.name)
            used.add(v)
            variant_of[c.name] = v
            self.emit(f"    {v}({struct_name(c)}),")
        self.emit("}")
        self.emit(f"pub fn tl_enc_{suffix}_enum(v: {ename}, mut w: std.bytes.Bytes) {{")
        self.emit("    match v {")
        for c in members:
            self.emit(f"        .{variant_of[c.name]}(x) => tl_enc_{fn_suffix(c.name)}(x, mut w),")
        self.emit("    }")
        self.emit("}")
        self.emit(f"pub fn tl_dec_{suffix}_enum(mut r: TlReader) -> {ename} fails {{ TlBad }} {{")
        self.emit("    let ctor = tl_rd_u32(mut r)?")
        self.emit("    match ctor {")
        for c in members:
            self.emit(f"        {c.cid}u32 => .{variant_of[c.name]}(tl_dec_{fn_suffix(c.name)}_fields(mut r)?),")
        self.emit("        _ => {")
        self.emit("            fail .Bad { at: r.pos, ctor: ctor }")
        self.emit("        },")
        self.emit("    }")
        self.emit("}")
        self.emit(f"pub fn tl_{suffix}_enum_ctor_id(v: {ename}) -> u32 {{")
        self.emit("    match v {")
        for c in members:
            self.emit(f"        .{variant_of[c.name]}(_) => {c.cid}u32,")
        self.emit("    }")
        self.emit("}")
        self.emit()
        return variant_of

    def gen_function_result(self, c):
        suffix = fn_suffix(c.name)
        bt = blood_type(c.result, self.types, self.boxed)
        self.emit(f"// {c.name} -> {c.result}")
        self.emit(f"pub fn tl_{suffix}_name() -> str {{ \"{c.name}\" }}")
        self.emit(f"pub fn tl_dec_{suffix}_result(mut r: TlReader) -> {bt} fails {{ TlBad }} {{")
        self.emit(f"    {self.dec_expr(c.result)}")
        self.emit("}")
        self.emit()

    def gen_vec_helpers(self):
        for (inner, bare), helper in sorted(self.vec_helpers.items(), key=lambda kv: kv[1]):
            bt = blood_type(inner, self.types, self.boxed)
            self.emit(f"priv fn {helper}(mut r: TlReader) -> Vec<{bt}> fails {{ TlBad }} {{")
            if not bare:
                self.emit("    let vc = tl_rd_u32(mut r)?")
                self.emit("    if vc != 481674261u32 { fail .Bad { at: r.pos, ctor: vc } }")
            self.emit("    let n = tl_rd_u32(mut r)?")
            self.emit("    if n.to_u64() > tl_reader_remaining(r) + 1u64 { fail .Bad { at: r.pos, ctor: n } }")
            self.emit(f"    let out: Vec<{bt}> = []")
            self.emit("    for _i in 0..n.to_u64() {")
            self.emit(f"        out.push({self.dec_expr(inner)})")
            self.emit("    }")
            self.emit("    out")
            self.emit("}")
        self.emit()

    def gen_ctor_name_table(self):
        self.emit("pub fn tl_ctor_name(ctor: u32) -> str {")
        self.emit("    match ctor {")
        for name in sorted(self.wanted):
            c = self.ctors[name]
            if c.cid is not None:
                self.emit(f"        {c.cid}u32 => \"{c.name}\",")
        self.emit("        _ => \"unknown\",")
        self.emit("    }")
        self.emit("}")
        self.emit()

    def gen_update_seq(self):
        # Extract pts/pts_count/qts from Update constructors when present.
        if "Update" not in self.types:
            return
        members = self.types["Update"]
        self.emit("// (pts, pts_count, qts); -1 when the constructor has no such field.")
        self.emit("pub fn tl_update_seq(v: TlUpdateEnum) -> (i32, i32, i32) {")
        self.emit("    match v {")
        for c in members:
            vname = pascal(c.name.split(".")[-1])
            names = {f.name for f in c.fields}
            cond = {f.name for f in c.fields if f.cond}

            def seq_field(nm, absent):
                if nm not in names:
                    return absent
                return f"(x.{nm} ?? {absent})" if nm in cond else f"x.{nm}"

            pts = seq_field("pts", "-1i32")
            cnt = seq_field("pts_count", "0i32")
            qts = seq_field("qts", "-1i32")
            bind = "x" if names & {"pts", "pts_count", "qts"} else "_"
            self.emit(f"        .{vname}({bind}) => ({pts}, {cnt}, {qts}),")
        self.emit("    }")
        self.emit("}")
        self.emit()

    def generate(self):
        self.vec_helpers = {}
        self.emit("namespace mtproto")
        self.emit()
        self.emit("// GENERATED by tools/tl_codegen.py from schema/api.tl + schema/mtproto.tl")
        self.emit("// (Telegram API layer 238; provenance in schema/PROVENANCE.md).")
        self.emit("// Do not edit by hand; rerun the generator.")
        self.emit(f"// Closure: {len(ROOT_METHODS_41)} Rust-invoked RPCs + {len(EXTRA_ROOTS)} extra roots + {len(LOGIN_ROOTS)} login roots + {len(MEDIA_ROOTS)} media/multi-DC roots + {len(EXECUTOR_ROOTS)} executor roots,")
        self.emit(f"// {len(self.wanted)} constructors, {len(self.types)} boxed types.")
        self.emit()
        # Constructors first (structs), enums after: Blood resolves
        # names package-wide regardless of order, but keep it readable.
        # Vector helpers are collected during emission and appended;
        # Blood has no declaration-order requirement.
        for name in sorted(self.wanted):
            self.gen_ctor(self.ctors[name])
        for tl_type in sorted(self.types):
            self.gen_enum(tl_type, self.types[tl_type])
        for m in ROOT_METHODS_41 + EXTRA_ROOTS + LOGIN_ROOTS + MEDIA_ROOTS + EXECUTOR_ROOTS:
            self.gen_function_result(self.ctors[m])
        for tl_type in sorted(self.default_types):
            members = self.types[tl_type]
            c = members[0]
            vname = pascal(c.name.split(".")[-1])
            self.emit(f"pub fn tl_default_{fn_suffix(tl_type)}_enum() -> {enum_name(tl_type)} {{")
            self.emit(f"    {enum_name(tl_type)}.{vname}({struct_name(c)} {{}})")
            self.emit("}")
        self.emit()
        self.gen_vec_helpers()
        self.gen_ctor_name_table()
        self.gen_update_seq()
        return "\n".join(self.lines) + "\n"


def main():
    ctors = parse_schema()
    wanted, types = closure(ctors)
    gen = Gen(ctors, wanted, types)
    text = gen.generate()
    if "--check" in sys.argv:
        if not OUT.exists() or OUT.read_text() != text:
            print("tl_gen.blood is stale; rerun tools/tl_codegen.py")
            return 1
        print("tl_gen.blood up to date")
        return 0
    OUT.write_text(text)
    fns = sum(1 for n in wanted if ctors[n].is_function)
    print(f"constructors={len(wanted)} functions={fns} types={len(types)} "
          f"boxed_fields={len(gen.boxed)} vec_helpers={len(gen.vec_helpers)} "
          f"lines={text.count(chr(10))}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
