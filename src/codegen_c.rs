//! Nova AST → C99 transpiler (native backend).
//!
//! Emits one self-contained C99 source file: a runtime prelude (tagged
//! `NvVal`, heap strings/arrays, the full 185-builtin stdlib, exact Nova
//! display / arithmetic / comparison semantics) followed by the compiled
//! program.
//!
//! Runtime errors mirror the VM byte-for-byte in shape:
//!   error: runtime error in <chunk> at line N: <message>
//! and exit with status 1.

use crate::ast;
use crate::ast::{AssignOp, AssignTarget, BinOp, Expr, Stmt, UnOp};
use std::collections::{HashMap, HashSet};

// ---------------------------------------------------------------------------
// Builtin registry (must match builtins.rs order; ids 0..=9 are VM-native)
// ---------------------------------------------------------------------------

const BUILTINS: &[(&str, u8)] = &[
    ("print", 0),
    ("len", 1),
    ("push", 2),
    ("pop", 3),
    ("str", 4),
    ("int", 5),
    ("float", 6),
    ("type", 7),
    ("assert", 8),
    ("range", 9),
    ("split", 10),
    ("join", 11),
    ("upper", 12),
    ("lower", 13),
    ("trim", 14),
    ("replace", 15),
    ("contains", 16),
    ("starts_with", 17),
    ("ends_with", 18),
    ("index_of", 19),
    ("substr", 20),
    ("chars", 21),
    ("ord", 22),
    ("chr", 23),
    ("repeat", 24),
    ("lines", 25),
    ("slice", 26),
    ("sort", 27),
    ("reverse", 28),
    ("sum", 29),
    ("find", 30),
    ("abs", 31),
    ("min", 32),
    ("max", 33),
    ("floor", 34),
    ("ceil", 35),
    ("round", 36),
    ("sqrt", 37),
    ("pow", 38),
    ("time_ms", 39),
    ("eprint", 40),
    ("env", 41),
    // builtins_map.rs (global ids 42..=47, appended after the core 42)
    ("map", 42),
    ("keys", 43),
    ("values", 44),
    ("has", 45),
    ("del", 46),
    ("get", 47),
    // builtins_encode.rs (48..=69)
    ("split_whitespace", 48),
    ("split_once", 49),
    ("trim_start", 50),
    ("trim_end", 51),
    ("pad_left", 52),
    ("pad_right", 53),
    ("count", 54),
    ("find_last", 55),
    ("is_digit", 56),
    ("is_alpha", 57),
    ("is_alnum", 58),
    ("is_space", 59),
    ("is_upper", 60),
    ("is_lower", 61),
    ("capitalize", 62),
    ("truncate", 63),
    ("base64_encode", 64),
    ("base64_decode", 65),
    ("hex_encode", 66),
    ("hex_decode", 67),
    ("url_encode", 68),
    ("url_decode", 69),
    // builtins_json.rs (70..=73)
    ("json_parse", 70),
    ("json_stringify", 71),
    ("json_pretty", 72),
    ("json_valid", 73),
    // builtins_crypto.rs (74..=84)
    ("sha256", 74),
    ("sha1", 75),
    ("md5", 76),
    ("crc32", 77),
    ("adler32", 78),
    ("hmac_sha256", 79),
    ("rand_seed", 80),
    ("rand_int", 81),
    ("rand_float", 82),
    ("rand_hex", 83),
    ("rand_below", 84),
    // builtins_mathx.rs (85..=102)
    ("sin", 85),
    ("cos", 86),
    ("tan", 87),
    ("asin", 88),
    ("acos", 89),
    ("atan", 90),
    ("atan2", 91),
    ("ln", 92),
    ("log10", 93),
    ("log2", 94),
    ("exp", 95),
    ("trunc", 96),
    ("sign", 97),
    ("clamp", 98),
    ("lerp", 99),
    ("hypot", 100),
    ("deg", 101),
    ("rad", 102),
    // builtins_io.rs (103..=115)
    ("read_file", 103),
    ("write_file", 104),
    ("append_file", 105),
    ("file_exists", 106),
    ("remove_file", 107),
    ("list_dir", 108),
    ("read_line", 109),
    ("read_all", 110),
    ("args", 111),
    ("exit", 112),
    ("cwd", 113),
    ("mkdir", 114),
    ("temp_dir", 115),
    // builtins_re.rs (116..=121)
    ("re_match", 116),
    ("re_find", 117),
    ("re_find_all", 118),
    ("re_replace", 119),
    ("re_split", 120),
    ("re_groups", 121),
    // builtins_path.rs (134..=139)
    ("path_join", 134),
    ("basename", 135),
    ("dirname", 136),
    ("extension", 137),
    ("path_normalize", 138),
    ("path_absolute", 139),
    // builtins_time.rs (140..=144)
    ("now_ms", 140),
    ("date_parts", 141),
    ("time_format", 142),
    ("days_in_month", 143),
    ("is_leap", 144),
    // builtins_system.rs (145..=154)
    ("platform", 145),
    ("arch", 146),
    ("cpu_count", 147),
    ("sleep_ms", 148),
    ("env_all", 149),
    ("hostname", 150),
    ("username", 151),
    ("home_dir", 152),
    ("exe_path", 153),
    ("pid", 154),
    // builtins_bits.rs (155..=165)
    ("popcount", 155),
    ("clz", 156),
    ("ctz", 157),
    ("bit_length", 158),
    ("rotl", 159),
    ("rotr", 160),
    ("bit_get", 161),
    ("bit_set", 162),
    ("bit_clear", 163),
    ("swap_bytes", 164),
    ("reverse_bits", 165),
    // builtins_net.rs (166..=174)
    ("tcp_connect", 166),
    ("tcp_send", 167),
    ("tcp_recv", 168),
    ("tcp_close", 169),
    ("tcp_shutdown", 170),
    ("http_get", 171),
    ("dns_lookup", 172),
    ("local_ip", 173),
    ("set_timeout", 174),
    // builtins_misc.rs (175..=184)
    ("csv_parse", 175),
    ("csv_format", 176),
    ("uuid4", 177),
    ("format_float", 178),
    ("parse_float", 179),
    ("hex_dump", 180),
    ("levenshtein", 181),
    ("slugify", 182),
    ("truncate_words", 183),
    ("percent", 184),
    // builtins_fmtx.rs (122..=133)
    ("format", 122),
    ("pad_center", 123),
    ("commafy", 124),
    ("bytes", 125),
    ("plural", 126),
    ("title_case", 127),
    ("snake_case", 128),
    ("camel_case", 129),
    ("kebab_case", 130),
    ("wrap", 131),
    ("indent", 132),
    ("center_block", 133),
];

fn builtin_id(name: &str) -> Option<u8> {
    BUILTINS.iter().find(|(n, _)| *n == name).map(|(_, i)| *i)
}

// ---------------------------------------------------------------------------
// Runtime prelude (C99)
// ---------------------------------------------------------------------------

const PRELUDE: &str = r####"/* ---- nova C runtime prelude ---- */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <stdarg.h>
#include <math.h>
#include <time.h>
#ifdef _WIN32
#include <io.h>
#include <direct.h>
#include <process.h>
#include <fcntl.h>
#include <sys/timeb.h>
#else
#include <unistd.h>
#include <sys/time.h>
#endif

#if defined(__GNUC__)
#pragma GCC diagnostic ignored "-Wunused-variable"
#pragma GCC diagnostic ignored "-Wunused-but-set-variable"
#pragma GCC diagnostic ignored "-Wparentheses"
#endif

typedef struct NvVal NvVal;
typedef struct NvStr { long len; char *data; } NvStr;
typedef struct NvArr { long len; long cap; NvVal *items; } NvArr;
typedef struct NvMap { long len; long cap; NvVal *keys; NvVal *vals; } NvMap;
typedef struct NvFn NvFn;
typedef NvVal (*NvFnPtr)(int argc, NvVal *argv, const char *chk, int line);
struct NvFn { NvFnPtr fn; const char *name; int arity; };
typedef struct NvBuiltin { int id; const char *name; } NvBuiltin;
/* Closures: a lambda chunk plus the values captured at creation time. */
typedef struct NvClosure NvClosure;
typedef struct NvClosureDef NvClosureDef;
typedef NvVal (*NvClosureFn)(int argc, NvVal *argv, NvVal *caps, const char *chk, int line);
struct NvClosureDef { NvClosureFn fn; const char *name; int arity; int ncap; };
struct NvClosure { const NvClosureDef *def; NvVal *caps; };

enum {
    NV_NIL = 0, NV_BOOL = 1, NV_INT = 2, NV_FLOAT = 3,
    NV_STR = 4, NV_ARR = 5, NV_RANGE = 6, NV_FN = 7, NV_BUILTIN = 8,
    NV_MAP = 9, NV_CLOSURE = 10
};

struct NvVal {
    int tag;
    union {
        int b;
        long long i;
        double f;
        NvStr *s;
        NvArr *a;
        NvMap *m;
        struct { long long start; long long end; } r;
        const NvFn *fn;
        const NvBuiltin *bi;
        NvClosure *c;
    } u;
};

const NvBuiltin nv_builtin_table[] = {
    [0] = {0, "print"},
    [1] = {1, "len"},
    [2] = {2, "push"},
    [3] = {3, "pop"},
    [4] = {4, "str"},
    [5] = {5, "int"},
    [6] = {6, "float"},
    [7] = {7, "type"},
    [8] = {8, "assert"},
    [9] = {9, "range"},
    [10] = {10, "split"},
    [11] = {11, "join"},
    [12] = {12, "upper"},
    [13] = {13, "lower"},
    [14] = {14, "trim"},
    [15] = {15, "replace"},
    [16] = {16, "contains"},
    [17] = {17, "starts_with"},
    [18] = {18, "ends_with"},
    [19] = {19, "index_of"},
    [20] = {20, "substr"},
    [21] = {21, "chars"},
    [22] = {22, "ord"},
    [23] = {23, "chr"},
    [24] = {24, "repeat"},
    [25] = {25, "lines"},
    [26] = {26, "slice"},
    [27] = {27, "sort"},
    [28] = {28, "reverse"},
    [29] = {29, "sum"},
    [30] = {30, "find"},
    [31] = {31, "abs"},
    [32] = {32, "min"},
    [33] = {33, "max"},
    [34] = {34, "floor"},
    [35] = {35, "ceil"},
    [36] = {36, "round"},
    [37] = {37, "sqrt"},
    [38] = {38, "pow"},
    [39] = {39, "time_ms"},
    [40] = {40, "eprint"},
    [41] = {41, "env"},
    [42] = {42, "map"},
    [43] = {43, "keys"},
    [44] = {44, "values"},
    [45] = {45, "has"},
    [46] = {46, "del"},
    [47] = {47, "get"},
    [48] = {48, "split_whitespace"},
    [49] = {49, "split_once"},
    [50] = {50, "trim_start"},
    [51] = {51, "trim_end"},
    [52] = {52, "pad_left"},
    [53] = {53, "pad_right"},
    [54] = {54, "count"},
    [55] = {55, "find_last"},
    [56] = {56, "is_digit"},
    [57] = {57, "is_alpha"},
    [58] = {58, "is_alnum"},
    [59] = {59, "is_space"},
    [60] = {60, "is_upper"},
    [61] = {61, "is_lower"},
    [62] = {62, "capitalize"},
    [63] = {63, "truncate"},
    [64] = {64, "base64_encode"},
    [65] = {65, "base64_decode"},
    [66] = {66, "hex_encode"},
    [67] = {67, "hex_decode"},
    [68] = {68, "url_encode"},
    [69] = {69, "url_decode"},
    [70] = {70, "json_parse"},
    [71] = {71, "json_stringify"},
    [72] = {72, "json_pretty"},
    [73] = {73, "json_valid"},
    [74] = {74, "sha256"},
    [75] = {75, "sha1"},
    [76] = {76, "md5"},
    [77] = {77, "crc32"},
    [78] = {78, "adler32"},
    [79] = {79, "hmac_sha256"},
    [80] = {80, "rand_seed"},
    [81] = {81, "rand_int"},
    [82] = {82, "rand_float"},
    [83] = {83, "rand_hex"},
    [84] = {84, "rand_below"},
    [85] = {85, "sin"},
    [86] = {86, "cos"},
    [87] = {87, "tan"},
    [88] = {88, "asin"},
    [89] = {89, "acos"},
    [90] = {90, "atan"},
    [91] = {91, "atan2"},
    [92] = {92, "ln"},
    [93] = {93, "log10"},
    [94] = {94, "log2"},
    [95] = {95, "exp"},
    [96] = {96, "trunc"},
    [97] = {97, "sign"},
    [98] = {98, "clamp"},
    [99] = {99, "lerp"},
    [100] = {100, "hypot"},
    [101] = {101, "deg"},
    [102] = {102, "rad"},
    [103] = {103, "read_file"},
    [104] = {104, "write_file"},
    [105] = {105, "append_file"},
    [106] = {106, "file_exists"},
    [107] = {107, "remove_file"},
    [108] = {108, "list_dir"},
    [109] = {109, "read_line"},
    [110] = {110, "read_all"},
    [111] = {111, "args"},
    [112] = {112, "exit"},
    [113] = {113, "cwd"},
    [114] = {114, "mkdir"},
    [115] = {115, "temp_dir"},
    [116] = {116, "re_match"},
    [117] = {117, "re_find"},
    [118] = {118, "re_find_all"},
    [119] = {119, "re_replace"},
    [120] = {120, "re_split"},
    [121] = {121, "re_groups"},
    [122] = {122, "format"},
    [123] = {123, "pad_center"},
    [124] = {124, "commafy"},
    [125] = {125, "bytes"},
    [126] = {126, "plural"},
    [127] = {127, "title_case"},
    [128] = {128, "snake_case"},
    [129] = {129, "camel_case"},
    [130] = {130, "kebab_case"},
    [131] = {131, "wrap"},
    [132] = {132, "indent"},
    [133] = {133, "center_block"},
    [134] = {134, "path_join"},
    [135] = {135, "basename"},
    [136] = {136, "dirname"},
    [137] = {137, "extension"},
    [138] = {138, "path_normalize"},
    [139] = {139, "path_absolute"},
    [140] = {140, "now_ms"},
    [141] = {141, "date_parts"},
    [142] = {142, "time_format"},
    [143] = {143, "days_in_month"},
    [144] = {144, "is_leap"},
    [145] = {145, "platform"},
    [146] = {146, "arch"},
    [147] = {147, "cpu_count"},
    [148] = {148, "sleep_ms"},
    [149] = {149, "env_all"},
    [150] = {150, "hostname"},
    [151] = {151, "username"},
    [152] = {152, "home_dir"},
    [153] = {153, "exe_path"},
    [154] = {154, "pid"},
    [155] = {155, "popcount"},
    [156] = {156, "clz"},
    [157] = {157, "ctz"},
    [158] = {158, "bit_length"},
    [159] = {159, "rotl"},
    [160] = {160, "rotr"},
    [161] = {161, "bit_get"},
    [162] = {162, "bit_set"},
    [163] = {163, "bit_clear"},
    [164] = {164, "swap_bytes"},
    [165] = {165, "reverse_bits"},
    [166] = {166, "tcp_connect"},
    [167] = {167, "tcp_send"},
    [168] = {168, "tcp_recv"},
    [169] = {169, "tcp_close"},
    [170] = {170, "tcp_shutdown"},
    [171] = {171, "http_get"},
    [172] = {172, "dns_lookup"},
    [173] = {173, "local_ip"},
    [174] = {174, "set_timeout"},
    [175] = {175, "csv_parse"},
    [176] = {176, "csv_format"},
    [177] = {177, "uuid4"},
    [178] = {178, "format_float"},
    [179] = {179, "parse_float"},
    [180] = {180, "hex_dump"},
    [181] = {181, "levenshtein"},
    [182] = {182, "slugify"},
    [183] = {183, "truncate_words"},
    [184] = {184, "percent"},
};

/* ---- allocation ---- */
void nv_die(const char *msg) {
    fprintf(stderr, "error: %s\n", msg);
    exit(1);
}
void *nv_alloc(size_t n) {
    void *p = malloc(n ? n : 1);
    if (!p) nv_die("out of memory");
    return p;
}
void *nv_realloc(void *p, size_t n) {
    void *q = realloc(p, n ? n : 1);
    if (!q) nv_die("out of memory");
    return q;
}

/* ---- exceptions ----
   The handler stack mirrors vm.rs: a try increments nv_handler_depth, a
   caught error decrements it, and a function returning out of a try
   decrements what is still active. An error sets nv_exc and unwinds through
   generated `if (nv_exc) ...` checks; with no handler it reports and exits. */
int nv_exc = 0;
NvVal nv_exc_val;
const char *nv_exc_chk = "";
int nv_exc_line = 0;
int nv_handler_depth = 0;
void nv_raise(NvStr *msg, const char *chk, int line);
NvVal nv_str_from_cstr(const char *s);

/* ---- errors ---- */
void nv_errorf(const char *chk, int line, const char *fmt, ...) {
    char buf[2048];
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(buf, sizeof buf, fmt, ap);
    va_end(ap);
    nv_raise(nv_str_from_cstr(buf).u.s, chk, line);
}
void nv_error_str(const char *chk, int line, NvStr *msg) {
    nv_raise(msg, chk, line);
}
void nv_arity_error(const char *name, int expected, int got, const char *chk, int line) {
    nv_errorf(chk, line, "function '%s' expects %d argument(s), got %d", name, expected, got);
}
NvVal nv_undefined(const char *name, const char *chk, int line) {
    nv_errorf(chk, line, "undefined variable '%s'", name);
    NvVal r;
    r.tag = NV_NIL;
    r.u.i = 0;
    return r;
}
/* Globals are absent until first assigned in the VM; the C backend tracks
   that with a per-global defined flag. */
NvVal nv_global_get(NvVal v, int defined, const char *name, const char *chk, int line) {
    if (!defined) {
        nv_errorf(chk, line, "undefined variable '%s'", name);
        NvVal r;
        r.tag = NV_NIL;
        r.u.i = 0;
        return r;
    }
    return v;
}

/* ---- value constructors ---- */
NvVal nv_nil(void) { NvVal v; v.tag = NV_NIL; v.u.i = 0; return v; }
NvVal nv_bool(int b) { NvVal v; v.tag = NV_BOOL; v.u.b = b ? 1 : 0; return v; }
NvVal nv_int(long long i) { NvVal v; v.tag = NV_INT; v.u.i = i; return v; }
NvVal nv_float(double f) { NvVal v; v.tag = NV_FLOAT; v.u.f = f; return v; }
NvVal nv_float_bits(unsigned long long bits) {
    double d;
    memcpy(&d, &bits, sizeof d);
    return nv_float(d);
}
NvVal nv_val_str(NvStr *s) { NvVal v; v.tag = NV_STR; v.u.s = s; return v; }
NvVal nv_val_arr(NvArr *a) { NvVal v; v.tag = NV_ARR; v.u.a = a; return v; }
NvVal nv_val_map(NvMap *m) { NvVal v; v.tag = NV_MAP; v.u.m = m; return v; }
NvVal nv_val_fn(const NvFn *f) { NvVal v; v.tag = NV_FN; v.u.fn = f; return v; }
NvVal nv_val_builtin(int id) {
    NvVal v;
    v.tag = NV_BUILTIN;
    v.u.bi = &nv_builtin_table[id];
    return v;
}
NvVal nv_val_closure(NvClosure *c) { NvVal v; v.tag = NV_CLOSURE; v.u.c = c; return v; }
NvVal nv_make_closure(const NvClosureDef *def, int ncap, NvVal *caps) {
    NvClosure *c = (NvClosure *)nv_alloc(sizeof(NvClosure));
    c->def = def;
    c->caps = (NvVal *)nv_alloc(sizeof(NvVal) * (ncap > 0 ? ncap : 1));
    for (int k = 0; k < ncap; k++) c->caps[k] = caps[k];
    return nv_val_closure(c);
}

const char *nv_type_name(NvVal v) {
    switch (v.tag) {
        case NV_NIL: return "nil";
        case NV_BOOL: return "bool";
        case NV_INT: return "int";
        case NV_FLOAT: return "float";
        case NV_STR: return "string";
        case NV_ARR: return "array";
        case NV_RANGE: return "range";
        case NV_FN: return "function";
        case NV_BUILTIN: return "builtin";
        case NV_MAP: return "map";
        case NV_CLOSURE: return "function";
    }
    return "nil";
}

int nv_truthy(NvVal v) {
    switch (v.tag) {
        case NV_NIL: return 0;
        case NV_BOOL: return v.u.b != 0;
        case NV_INT: return v.u.i != 0;
        case NV_FLOAT: return v.u.f != 0.0;
        case NV_STR: return v.u.s->len != 0;
        default: return 1;
    }
}

/* ---- byte buffer ---- */
typedef struct { char *data; long len; long cap; } NvBuf;
void nv_buf_init(NvBuf *b) {
    b->len = 0;
    b->cap = 16;
    b->data = (char *)nv_alloc(16);
}
void nv_buf_reserve(NvBuf *b, long extra) {
    long need = b->len + extra + 1;
    if (need > b->cap) {
        long nc = b->cap * 2;
        while (nc < need) nc *= 2;
        b->data = (char *)nv_realloc(b->data, (size_t)nc);
        b->cap = nc;
    }
}
void nv_buf_putc(NvBuf *b, char c) {
    nv_buf_reserve(b, 1);
    b->data[b->len++] = c;
}
void nv_buf_putn(NvBuf *b, const char *s, long n) {
    nv_buf_reserve(b, n);
    if (n > 0) memcpy(b->data + b->len, s, (size_t)n);
    b->len += n;
}
void nv_buf_puts(NvBuf *b, const char *s) { nv_buf_putn(b, s, (long)strlen(s)); }
NvStr *nv_buf_finish(NvBuf *b) {
    NvStr *s = (NvStr *)nv_alloc(sizeof(NvStr));
    s->len = b->len;
    s->data = b->data;
    s->data[b->len] = '\0';
    return s;
}

/* ---- strings / arrays ---- */
NvStr *nv_str_new(const char *data, long len) {
    NvStr *s = (NvStr *)nv_alloc(sizeof(NvStr));
    s->data = (char *)nv_alloc((size_t)len + 1);
    if (len > 0) memcpy(s->data, data, (size_t)len);
    s->data[len] = '\0';
    s->len = len;
    return s;
}
NvVal nv_str_lit(const char *data, long len) { return nv_val_str(nv_str_new(data, len)); }
NvVal nv_str_from_cstr(const char *s) { return nv_val_str(nv_str_new(s, (long)strlen(s))); }

/* ---- raising ---- */
void nv_raise(NvStr *msg, const char *chk, int line) {
    if (nv_exc) return; /* first error wins while unwinding */
    if (nv_handler_depth > 0) {
        nv_exc = 1;
        nv_exc_val = nv_val_str(msg);
        nv_exc_chk = chk;
        nv_exc_line = line;
        return;
    }
    fprintf(stderr, "error: runtime error in %s at line %d: ", chk, line);
    fwrite(msg->data, 1, (size_t)msg->len, stderr);
    fputc('\n', stderr);
    exit(1);
}

NvArr *nv_arr_new(long cap) {
    NvArr *a = (NvArr *)nv_alloc(sizeof(NvArr));
    a->len = 0;
    a->cap = cap > 0 ? cap : 4;
    a->items = (NvVal *)nv_alloc(sizeof(NvVal) * (size_t)a->cap);
    return a;
}
void nv_arr_push(NvArr *a, NvVal v) {
    if (a->len == a->cap) {
        a->cap *= 2;
        a->items = (NvVal *)nv_realloc(a->items, sizeof(NvVal) * (size_t)a->cap);
    }
    a->items[a->len++] = v;
}
NvVal nv_array_from(long n, const NvVal *items) {
    NvArr *a = nv_arr_new(n);
    if (n > 0) memcpy(a->items, items, sizeof(NvVal) * (size_t)n);
    a->len = n;
    return nv_val_arr(a);
}

/* ---- maps: insertion-ordered assoc list (mirrors value.rs) ---- */
NvMap *nv_map_alloc(void) {
    NvMap *m = (NvMap *)nv_alloc(sizeof(NvMap));
    m->len = 0;
    m->cap = 4;
    m->keys = (NvVal *)nv_alloc(sizeof(NvVal) * (size_t)m->cap);
    m->vals = (NvVal *)nv_alloc(sizeof(NvVal) * (size_t)m->cap);
    return m;
}
NvVal nv_map_new(void) { return nv_val_map(nv_map_alloc()); }

/* ---- utf-8 ---- */
int nv_utf8_decode(const unsigned char *s, long len, long i, long *next) {
    unsigned char c = s[i];
    if (c < 0x80) { *next = i + 1; return c; }
    int cp, extra;
    if ((c & 0xE0) == 0xC0) { cp = c & 0x1F; extra = 1; }
    else if ((c & 0xF0) == 0xE0) { cp = c & 0x0F; extra = 2; }
    else if ((c & 0xF8) == 0xF0) { cp = c & 0x07; extra = 3; }
    else { *next = i + 1; return c; }
    long j = i + 1;
    for (int k = 0; k < extra; k++) {
        if (j >= len || (s[j] & 0xC0) != 0x80) { *next = i + 1; return c; }
        cp = (cp << 6) | (s[j] & 0x3F);
        j++;
    }
    *next = j;
    return cp;
}
long nv_utf8_encode(int cp, char *out) {
    if (cp < 0x80) { out[0] = (char)cp; return 1; }
    if (cp < 0x800) {
        out[0] = (char)(0xC0 | (cp >> 6));
        out[1] = (char)(0x80 | (cp & 0x3F));
        return 2;
    }
    if (cp < 0x10000) {
        out[0] = (char)(0xE0 | (cp >> 12));
        out[1] = (char)(0x80 | ((cp >> 6) & 0x3F));
        out[2] = (char)(0x80 | (cp & 0x3F));
        return 3;
    }
    out[0] = (char)(0xF0 | (cp >> 18));
    out[1] = (char)(0x80 | ((cp >> 12) & 0x3F));
    out[2] = (char)(0x80 | ((cp >> 6) & 0x3F));
    out[3] = (char)(0x80 | (cp & 0x3F));
    return 4;
}
long nv_utf8_count(const char *s, long len) {
    long c = 0;
    for (long i = 0; i < len; i++)
        if (((unsigned char)s[i] & 0xC0) != 0x80) c++;
    return c;
}
/* byte offset of char index ci (returns len if past the end) */
long nv_utf8_byte_of_char(const char *s, long len, long ci) {
    long i = 0, c = 0;
    while (i < len && c < ci) {
        i++;
        while (i < len && ((unsigned char)s[i] & 0xC0) == 0x80) i++;
        c++;
    }
    return i;
}

/* ---- numeric helpers ---- */
long long nv_wrap_add(long long a, long long b) {
    return (long long)((unsigned long long)a + (unsigned long long)b);
}
long long nv_wrap_sub(long long a, long long b) {
    return (long long)((unsigned long long)a - (unsigned long long)b);
}
long long nv_wrap_mul(long long a, long long b) {
    return (long long)((unsigned long long)a * (unsigned long long)b);
}
long long nv_wrap_pow(long long base, unsigned int e) {
    unsigned long long b = (unsigned long long)base;
    unsigned long long acc = 1;
    while (e > 0) {
        if (e & 1u) acc *= b;
        b *= b;
        e >>= 1;
    }
    return (long long)acc;
}
long long nv_sat_add(long long a, long long b) {
    if (b > 0 && a > 9223372036854775807LL - b) return 9223372036854775807LL;
    if (b < 0 && a < (-9223372036854775807LL - 1) - b) return (-9223372036854775807LL - 1);
    return a + b;
}
long long nv_clamp(long long v, long long lo, long long hi) {
    return v < lo ? lo : (v > hi ? hi : v);
}

int nv_f64_total_cmp(double a, double b) {
    uint64_t ua, ub;
    memcpy(&ua, &a, 8);
    memcpy(&ub, &b, 8);
    int64_t ia = (int64_t)ua;
    int64_t ib = (int64_t)ub;
    ia ^= (int64_t)(((uint64_t)(ia >> 63)) >> 1);
    ib ^= (int64_t)(((uint64_t)(ib >> 63)) >> 1);
    if (ia < ib) return -1;
    if (ia > ib) return 1;
    return 0;
}

/* ---- float display (mirrors value.rs display()) ---- */
void nv_buf_float(NvBuf *b, double f) {
    if (isnan(f)) { nv_buf_puts(b, "NaN"); return; }
    if (isinf(f)) { nv_buf_puts(b, f < 0 ? "-inf" : "inf"); return; }
    if (f == trunc(f) && fabs(f) < 1e15) {
        char buf[64];
        snprintf(buf, sizeof buf, "%.0f", f);
        nv_buf_puts(b, buf);
        return;
    }
    int sign = signbit(f) ? 1 : 0;
    double a = fabs(f);
    char eb[64];
    int p;
    for (p = 1; p <= 17; p++) {
        snprintf(eb, sizeof eb, "%.*e", p - 1, a);
        if (strtod(eb, NULL) == a) break;
    }
    if (p > 17) { p = 17; snprintf(eb, sizeof eb, "%.*e", p - 1, a); }
    char digits[40];
    int nd = 0;
    const char *q = eb;
    while (*q && *q != 'e' && *q != 'E') {
        if (*q >= '0' && *q <= '9') digits[nd++] = *q;
        q++;
    }
    digits[nd] = '\0';
    int e = (*q == 'e' || *q == 'E') ? atoi(q + 1) : 0;
    if (sign) nv_buf_putc(b, '-');
    if (e >= nd - 1) {
        nv_buf_putn(b, digits, nd);
        for (int k = 0; k < e - (nd - 1); k++) nv_buf_putc(b, '0');
    } else if (e >= 0) {
        nv_buf_putn(b, digits, e + 1);
        nv_buf_putc(b, '.');
        nv_buf_putn(b, digits + e + 1, nd - e - 1);
    } else {
        nv_buf_puts(b, "0.");
        for (int k = 0; k < -e - 1; k++) nv_buf_putc(b, '0');
        nv_buf_putn(b, digits, nd);
    }
}

void nv_buf_display(NvBuf *b, NvVal v) {
    char tmp[64];
    switch (v.tag) {
        case NV_NIL: nv_buf_puts(b, "nil"); break;
        case NV_BOOL: nv_buf_puts(b, v.u.b ? "true" : "false"); break;
        case NV_INT:
            snprintf(tmp, sizeof tmp, "%lld", v.u.i);
            nv_buf_puts(b, tmp);
            break;
        case NV_FLOAT: nv_buf_float(b, v.u.f); break;
        case NV_STR: nv_buf_putn(b, v.u.s->data, v.u.s->len); break;
        case NV_ARR:
            nv_buf_putc(b, '[');
            for (long k = 0; k < v.u.a->len; k++) {
                if (k) nv_buf_puts(b, ", ");
                nv_buf_display(b, v.u.a->items[k]);
            }
            nv_buf_putc(b, ']');
            break;
        case NV_MAP:
            nv_buf_putc(b, '{');
            for (long k = 0; k < v.u.m->len; k++) {
                if (k) nv_buf_puts(b, ", ");
                NvVal key = v.u.m->keys[k];
                if (key.tag == NV_STR) nv_buf_putc(b, '"');
                nv_buf_display(b, key);
                if (key.tag == NV_STR) nv_buf_putc(b, '"');
                nv_buf_puts(b, ": ");
                nv_buf_display(b, v.u.m->vals[k]);
            }
            nv_buf_putc(b, '}');
            break;
        case NV_RANGE:
            snprintf(tmp, sizeof tmp, "%lld..%lld", v.u.r.start, v.u.r.end);
            nv_buf_puts(b, tmp);
            break;
        case NV_FN: nv_buf_puts(b, "<function>"); break;
        case NV_BUILTIN: nv_buf_puts(b, "<builtin>"); break;
        case NV_CLOSURE: nv_buf_puts(b, "<function>"); break;
    }
}
NvStr *nv_display(NvVal v) {
    NvBuf b;
    nv_buf_init(&b);
    nv_buf_display(&b, v);
    return nv_buf_finish(&b);
}

/* Throw a value: strings carry their bytes, anything else uses display(). */
void nv_throw_val(NvVal v, const char *chk, int line) {
    NvBuf b;
    nv_buf_init(&b);
    if (v.tag == NV_STR) nv_buf_putn(&b, v.u.s->data, v.u.s->len);
    else nv_buf_display(&b, v);
    nv_raise(nv_buf_finish(&b), chk, line);
}
/* An exception reached the top level: report it exactly like vm.rs does. */
void nv_report_uncaught(void) {
    fprintf(stderr, "error: runtime error in %s at line %d: ", nv_exc_chk, nv_exc_line);
    if (nv_exc_val.tag == NV_STR) {
        fwrite(nv_exc_val.u.s->data, 1, (size_t)nv_exc_val.u.s->len, stderr);
    } else {
        NvBuf b;
        nv_buf_init(&b);
        nv_buf_display(&b, nv_exc_val);
        fwrite(b.data, 1, (size_t)b.len, stderr);
    }
    fputc('\n', stderr);
    exit(1);
}

/* ---- equality / ordering ---- */
int nv_eq(NvVal a, NvVal b) {
    if (a.tag == b.tag) {
        switch (a.tag) {
            case NV_NIL: return 1;
            case NV_BOOL: return (a.u.b != 0) == (b.u.b != 0);
            case NV_INT: return a.u.i == b.u.i;
            case NV_FLOAT: return a.u.f == b.u.f;
            case NV_STR:
                return a.u.s->len == b.u.s->len &&
                       (a.u.s->len == 0 ||
                        memcmp(a.u.s->data, b.u.s->data, (size_t)a.u.s->len) == 0);
            case NV_ARR: {
                if (a.u.a == b.u.a) return 1;
                if (a.u.a->len != b.u.a->len) return 0;
                for (long k = 0; k < a.u.a->len; k++)
                    if (!nv_eq(a.u.a->items[k], b.u.a->items[k])) return 0;
                return 1;
            }
            case NV_MAP: {
                NvMap *x = a.u.m;
                NvMap *y = b.u.m;
                if (x == y) return 1;
                if (x->len != y->len) return 0;
                /* deep, insensitive to insertion order (mirrors map_eq_raw) */
                for (long k = 0; k < x->len; k++) {
                    int found = 0;
                    for (long j = 0; j < y->len; j++) {
                        if (nv_eq(x->keys[k], y->keys[j])) {
                            if (!nv_eq(x->vals[k], y->vals[j])) return 0;
                            found = 1;
                            break;
                        }
                    }
                    if (!found) return 0;
                }
                return 1;
            }
            case NV_RANGE:
                return a.u.r.start == b.u.r.start && a.u.r.end == b.u.r.end;
            case NV_FN: return a.u.fn == b.u.fn;
            case NV_BUILTIN: return a.u.bi->id == b.u.bi->id;
            case NV_CLOSURE: return a.u.c == b.u.c;
        }
        return 1;
    }
    if (a.tag == NV_INT && b.tag == NV_FLOAT) return (double)a.u.i == b.u.f;
    if (a.tag == NV_FLOAT && b.tag == NV_INT) return a.u.f == (double)b.u.i;
    return 0;
}
NvVal nv_eqv(NvVal a, NvVal b) { return nv_bool(nv_eq(a, b)); }
NvVal nv_nev(NvVal a, NvVal b) { return nv_bool(!nv_eq(a, b)); }

/* ---- map operations (insertion-ordered assoc list, mirrors value.rs) ---- */
void nv_map_set(NvMap *m, NvVal key, NvVal val) {
    for (long k = 0; k < m->len; k++) {
        if (nv_eq(m->keys[k], key)) {
            m->vals[k] = val;
            return;
        }
    }
    if (m->len == m->cap) {
        m->cap *= 2;
        m->keys = (NvVal *)nv_realloc(m->keys, sizeof(NvVal) * (size_t)m->cap);
        m->vals = (NvVal *)nv_realloc(m->vals, sizeof(NvVal) * (size_t)m->cap);
    }
    m->keys[m->len] = key;
    m->vals[m->len] = val;
    m->len++;
}
NvVal nv_map_get(NvMap *m, NvVal key, int *found) {
    for (long k = 0; k < m->len; k++) {
        if (nv_eq(m->keys[k], key)) {
            *found = 1;
            return m->vals[k];
        }
    }
    *found = 0;
    return nv_nil();
}
int nv_map_del(NvMap *m, NvVal key) {
    for (long k = 0; k < m->len; k++) {
        if (nv_eq(m->keys[k], key)) {
            long rest = m->len - k - 1;
            if (rest > 0) {
                memmove(m->keys + k, m->keys + k + 1, sizeof(NvVal) * (size_t)rest);
                memmove(m->vals + k, m->vals + k + 1, sizeof(NvVal) * (size_t)rest);
            }
            m->len--;
            return 1;
        }
    }
    return 0;
}

/* returns -1 / 0 / 1; NaN unordered compares Equal (mirrors partial_cmp unwrap_or) */
int nv_compare(NvVal a, NvVal b, const char *chk, int line) {
    if (a.tag == NV_INT && b.tag == NV_INT)
        return a.u.i < b.u.i ? -1 : (a.u.i > b.u.i ? 1 : 0);
    if (a.tag == NV_FLOAT && b.tag == NV_FLOAT) {
        double x = a.u.f, y = b.u.f;
        if (x < y) return -1;
        if (x > y) return 1;
        return 0;
    }
    if (a.tag == NV_INT && b.tag == NV_FLOAT) {
        double x = (double)a.u.i, y = b.u.f;
        if (x < y) return -1;
        if (x > y) return 1;
        return 0;
    }
    if (a.tag == NV_FLOAT && b.tag == NV_INT) {
        double x = a.u.f, y = (double)b.u.i;
        if (x < y) return -1;
        if (x > y) return 1;
        return 0;
    }
    if (a.tag == NV_STR && b.tag == NV_STR) {
        long n = a.u.s->len < b.u.s->len ? a.u.s->len : b.u.s->len;
        int c = n > 0 ? memcmp(a.u.s->data, b.u.s->data, (size_t)n) : 0;
        if (c != 0) return c < 0 ? -1 : 1;
        return a.u.s->len < b.u.s->len ? -1 : (a.u.s->len > b.u.s->len ? 1 : 0);
    }
    nv_errorf(chk, line, "cannot compare %s and %s", nv_type_name(a), nv_type_name(b));
    return 0;
}
NvVal nv_lt(NvVal a, NvVal b, const char *chk, int line) {
    return nv_bool(nv_compare(a, b, chk, line) < 0);
}
NvVal nv_le(NvVal a, NvVal b, const char *chk, int line) {
    return nv_bool(nv_compare(a, b, chk, line) <= 0);
}
NvVal nv_gt(NvVal a, NvVal b, const char *chk, int line) {
    return nv_bool(nv_compare(a, b, chk, line) > 0);
}
NvVal nv_ge(NvVal a, NvVal b, const char *chk, int line) {
    return nv_bool(nv_compare(a, b, chk, line) >= 0);
}

/* ---- arithmetic ---- */
NvVal nv_add(NvVal a, NvVal b, const char *chk, int line) {
    if (a.tag == NV_INT && b.tag == NV_INT) return nv_int(nv_wrap_add(a.u.i, b.u.i));
    if (a.tag == NV_FLOAT && b.tag == NV_FLOAT) return nv_float(a.u.f + b.u.f);
    if (a.tag == NV_INT && b.tag == NV_FLOAT) return nv_float((double)a.u.i + b.u.f);
    if (a.tag == NV_FLOAT && b.tag == NV_INT) return nv_float(a.u.f + (double)b.u.i);
    if (a.tag == NV_STR) {
        NvBuf buf;
        nv_buf_init(&buf);
        nv_buf_putn(&buf, a.u.s->data, a.u.s->len);
        nv_buf_display(&buf, b);
        return nv_val_str(nv_buf_finish(&buf));
    }
    if (b.tag == NV_STR) {
        NvBuf buf;
        nv_buf_init(&buf);
        nv_buf_display(&buf, a);
        nv_buf_putn(&buf, b.u.s->data, b.u.s->len);
        return nv_val_str(nv_buf_finish(&buf));
    }
    nv_errorf(chk, line, "cannot add %s and %s", nv_type_name(a), nv_type_name(b));
    return nv_nil();
}
NvVal nv_sub(NvVal a, NvVal b, const char *chk, int line) {
    if (a.tag == NV_INT && b.tag == NV_INT) return nv_int(nv_wrap_sub(a.u.i, b.u.i));
    if (a.tag == NV_FLOAT && b.tag == NV_FLOAT) return nv_float(a.u.f - b.u.f);
    if (a.tag == NV_INT && b.tag == NV_FLOAT) return nv_float((double)a.u.i - b.u.f);
    if (a.tag == NV_FLOAT && b.tag == NV_INT) return nv_float(a.u.f - (double)b.u.i);
    nv_errorf(chk, line, "cannot subtract %s and %s", nv_type_name(a), nv_type_name(b));
    return nv_nil();
}
NvVal nv_mul(NvVal a, NvVal b, const char *chk, int line) {
    if (a.tag == NV_INT && b.tag == NV_INT) return nv_int(nv_wrap_mul(a.u.i, b.u.i));
    if (a.tag == NV_FLOAT && b.tag == NV_FLOAT) return nv_float(a.u.f * b.u.f);
    if (a.tag == NV_INT && b.tag == NV_FLOAT) return nv_float((double)a.u.i * b.u.f);
    if (a.tag == NV_FLOAT && b.tag == NV_INT) return nv_float(a.u.f * (double)b.u.i);
    nv_errorf(chk, line, "cannot multiply %s and %s", nv_type_name(a), nv_type_name(b));
    return nv_nil();
}
NvVal nv_div(NvVal a, NvVal b, const char *chk, int line) {
    if (a.tag == NV_INT && b.tag == NV_INT) {
        if (b.u.i == 0) {
            nv_errorf(chk, line, "division by zero");
            return nv_nil();
        }
        if (a.u.i == (-9223372036854775807LL - 1) && b.u.i == -1) {
            nv_errorf(chk, line, "division overflow");
            return nv_nil();
        }
        return nv_int(a.u.i / b.u.i);
    }
    if (a.tag == NV_FLOAT && b.tag == NV_FLOAT) return nv_float(a.u.f / b.u.f);
    if (a.tag == NV_INT && b.tag == NV_FLOAT) return nv_float((double)a.u.i / b.u.f);
    if (a.tag == NV_FLOAT && b.tag == NV_INT) return nv_float(a.u.f / (double)b.u.i);
    nv_errorf(chk, line, "cannot divide %s and %s", nv_type_name(a), nv_type_name(b));
    return nv_nil();
}
NvVal nv_mod(NvVal a, NvVal b, const char *chk, int line) {
    if (a.tag == NV_INT && b.tag == NV_INT) {
        if (b.u.i == 0) {
            nv_errorf(chk, line, "modulo by zero");
            return nv_nil();
        }
        if (b.u.i == -1) return nv_int(0);
        return nv_int(a.u.i % b.u.i);
    }
    /* Floats use the f64 remainder (Rust `%`): sign of the dividend, NaN for 0. */
    if (a.tag == NV_FLOAT && b.tag == NV_FLOAT) return nv_float(fmod(a.u.f, b.u.f));
    if (a.tag == NV_INT && b.tag == NV_FLOAT) return nv_float(fmod((double)a.u.i, b.u.f));
    if (a.tag == NV_FLOAT && b.tag == NV_INT) return nv_float(fmod(a.u.f, (double)b.u.i));
    nv_errorf(chk, line, "cannot mod %s and %s", nv_type_name(a), nv_type_name(b));
    return nv_nil();
}
NvVal nv_neg(NvVal a, const char *chk, int line) {
    if (a.tag == NV_INT) return nv_int((long long)(0ULL - (unsigned long long)a.u.i));
    if (a.tag == NV_FLOAT) return nv_float(-a.u.f);
    nv_errorf(chk, line, "cannot negate %s", nv_type_name(a));
    return nv_nil();
}
NvVal nv_not(NvVal a) { return nv_bool(!nv_truthy(a)); }

/* ---- bitwise (int-only; shifts mask the count to 0..63 like the VM) ---- */
NvVal nv_bitand(NvVal a, NvVal b, const char *chk, int line) {
    if (a.tag == NV_INT && b.tag == NV_INT) return nv_int(a.u.i & b.u.i);
    nv_errorf(chk, line, "cannot apply '&' to %s and %s", nv_type_name(a), nv_type_name(b));
    return nv_nil();
}
NvVal nv_bitor(NvVal a, NvVal b, const char *chk, int line) {
    if (a.tag == NV_INT && b.tag == NV_INT) return nv_int(a.u.i | b.u.i);
    nv_errorf(chk, line, "cannot apply '|' to %s and %s", nv_type_name(a), nv_type_name(b));
    return nv_nil();
}
NvVal nv_bitxor(NvVal a, NvVal b, const char *chk, int line) {
    if (a.tag == NV_INT && b.tag == NV_INT) return nv_int(a.u.i ^ b.u.i);
    nv_errorf(chk, line, "cannot apply '^' to %s and %s", nv_type_name(a), nv_type_name(b));
    return nv_nil();
}
NvVal nv_shl(NvVal a, NvVal b, const char *chk, int line) {
    if (a.tag == NV_INT && b.tag == NV_INT)
        return nv_int((long long)((unsigned long long)a.u.i << ((unsigned long long)b.u.i & 63)));
    nv_errorf(chk, line, "cannot apply '<<' to %s and %s", nv_type_name(a), nv_type_name(b));
    return nv_nil();
}
NvVal nv_shr(NvVal a, NvVal b, const char *chk, int line) {
    if (a.tag == NV_INT && b.tag == NV_INT)
        return nv_int(a.u.i >> ((unsigned long long)b.u.i & 63));
    nv_errorf(chk, line, "cannot apply '>>' to %s and %s", nv_type_name(a), nv_type_name(b));
    return nv_nil();
}
NvVal nv_bitnot(NvVal a, const char *chk, int line) {
    if (a.tag == NV_INT) return nv_int(~a.u.i);
    nv_errorf(chk, line, "cannot apply '~' to %s", nv_type_name(a));
    return nv_nil();
}

/* ---- range / indexing / iteration ---- */
NvVal nv_make_range(NvVal a, NvVal b, const char *chk, int line) {
    if (a.tag == NV_INT && b.tag == NV_INT) {
        NvVal v;
        v.tag = NV_RANGE;
        v.u.r.start = a.u.i;
        v.u.r.end = b.u.i;
        return v;
    }
    nv_errorf(chk, line, "range bounds must be ints, got %s and %s",
              nv_type_name(a), nv_type_name(b));
    return nv_nil();
}

NvVal nv_get_index(NvVal target, NvVal idx, const char *chk, int line) {
    if (target.tag == NV_MAP) {
        int found = 0;
        NvVal r = nv_map_get(target.u.m, idx, &found);
        if (!found) {
            NvBuf b;
            nv_buf_init(&b);
            nv_buf_puts(&b, "key not found: ");
            nv_buf_display(&b, idx);
            nv_error_str(chk, line, nv_buf_finish(&b));
            return nv_nil();
        }
        return r;
    }
    if (idx.tag != NV_INT) {
        nv_errorf(chk, line, "index must be an int, got %s", nv_type_name(idx));
        return nv_nil();
    }
    long long i = idx.u.i;
    if (target.tag == NV_ARR) {
        long long len = target.u.a->len;
        if (i < 0) i += len;
        if (i < 0 || i >= len) {
            nv_errorf(chk, line, "index %lld out of range (length %lld)", idx.u.i, len);
            return nv_nil();
        }
        return target.u.a->items[i];
    }
    if (target.tag == NV_STR) {
        long long count = nv_utf8_count(target.u.s->data, target.u.s->len);
        if (i < 0) i += count;
        if (i < 0 || i >= count) {
            nv_errorf(chk, line, "index %lld out of range (length %lld)", idx.u.i, count);
            return nv_nil();
        }
        long b = nv_utf8_byte_of_char(target.u.s->data, target.u.s->len, (long)i);
        long next;
        int cp = nv_utf8_decode((const unsigned char *)target.u.s->data, target.u.s->len, b, &next);
        char out[4];
        long n = nv_utf8_encode(cp, out);
        return nv_val_str(nv_str_new(out, n));
    }
    if (target.tag == NV_RANGE) {
        long long len = nv_wrap_sub(target.u.r.end, target.u.r.start);
        if (len < 0) len = 0;
        if (i < 0) i += len;
        if (i < 0 || i >= len) {
            nv_errorf(chk, line, "index %lld out of range (length %lld)", idx.u.i, len);
            return nv_nil();
        }
        return nv_int(target.u.r.start + i);
    }
    nv_errorf(chk, line, "%s is not indexable", nv_type_name(target));
    return nv_nil();
}

void nv_set_index(NvVal target, NvVal idx, NvVal val, const char *chk, int line) {
    if (target.tag == NV_MAP) {
        nv_map_set(target.u.m, idx, val);
    } else if (target.tag == NV_ARR) {
        if (idx.tag != NV_INT) {
            nv_errorf(chk, line, "array index must be an int, got %s", nv_type_name(idx));
            return;
        }
        long long i = idx.u.i;
        long long len = target.u.a->len;
        if (i < 0) i += len;
        if (i < 0 || i >= len) {
            nv_errorf(chk, line, "index %lld out of range (length %lld)", idx.u.i, len);
            return;
        }
        target.u.a->items[i] = val;
    } else {
        nv_errorf(chk, line, "cannot assign into %s value", nv_type_name(target));
    }
}

long long nv_iter_len(NvVal it, const char *chk, int line) {
    if (it.tag == NV_RANGE) {
        long long d = nv_wrap_sub(it.u.r.end, it.u.r.start);
        return d > 0 ? d : 0;
    }
    if (it.tag == NV_ARR) return it.u.a->len;
    if (it.tag == NV_MAP) return it.u.m->len;
    if (it.tag == NV_STR) return nv_utf8_count(it.u.s->data, it.u.s->len);
    nv_errorf(chk, line, "%s is not iterable", nv_type_name(it));
    return 0;
}
NvVal nv_iter_get(NvVal it, long long i, const char *chk, int line) {
    if (it.tag == NV_RANGE) return nv_int(it.u.r.start + i);
    if (it.tag == NV_ARR) {
        if (i < 0 || i >= it.u.a->len) {
            nv_errorf(chk, line, "iteration index out of range");
            return nv_nil();
        }
        return it.u.a->items[i];
    }
    if (it.tag == NV_MAP) {
        /* iterating a map yields its keys in insertion order */
        if (i < 0 || i >= it.u.m->len) {
            nv_errorf(chk, line, "iteration index out of range");
            return nv_nil();
        }
        return it.u.m->keys[i];
    }
    if (it.tag == NV_STR) {
        long b = nv_utf8_byte_of_char(it.u.s->data, it.u.s->len, (long)i);
        if (b >= it.u.s->len) return nv_val_str(nv_str_new("", 0));
        long next;
        int cp = nv_utf8_decode((const unsigned char *)it.u.s->data, it.u.s->len, b, &next);
        char out[4];
        long n = nv_utf8_encode(cp, out);
        return nv_val_str(nv_str_new(out, n));
    }
    nv_errorf(chk, line, "%s is not iterable", nv_type_name(it));
    return nv_nil();
}

/* ---- dispatch ---- */
NvVal nv_builtin_dispatch(int id, int argc, NvVal *args, const char *chk, int line);

NvVal nv_call_val(NvVal callee, int argc, NvVal *argv, const char *chk, int line) {
    if (callee.tag == NV_FN) {
        if (argc != callee.u.fn->arity) {
            nv_errorf(chk, line, "function '%s' expects %d argument(s), got %d",
                      callee.u.fn->name, callee.u.fn->arity, argc);
            return nv_nil();
        }
        return callee.u.fn->fn(argc, argv, chk, line);
    }
    if (callee.tag == NV_CLOSURE) {
        const NvClosureDef *def = callee.u.c->def;
        if (argc != def->arity) {
            nv_errorf(chk, line, "function '%s' expects %d argument(s), got %d",
                      def->name, def->arity, argc);
            return nv_nil();
        }
        return def->fn(argc, argv, callee.u.c->caps, chk, line);
    }
    if (callee.tag == NV_BUILTIN)
        return nv_builtin_dispatch(callee.u.bi->id, argc, argv, chk, line);
    nv_errorf(chk, line, "%s is not callable", nv_type_name(callee));
    return nv_nil();
}

/* ---- builtin helpers ---- */
void nv_bi_arity(const char *name, int argc, int n, const char *chk, int line) {
    if (argc != n) nv_errorf(chk, line, "%s expects %d argument(s)", name, n);
}
/* After a raise the helper returns a harmless empty value: generated code
   checks nv_exc before using the result, so the placeholder never escapes. */
NvStr *nv_bi_need_str(const char *name, NvVal v, const char *chk, int line) {
    static NvStr empty = {0, (char *)""};
    if (v.tag != NV_STR) {
        nv_errorf(chk, line, "%s expects a string, got %s", name, nv_type_name(v));
        return &empty;
    }
    return v.u.s;
}
long long nv_bi_need_int(const char *name, NvVal v, const char *chk, int line) {
    if (v.tag != NV_INT) {
        nv_errorf(chk, line, "%s expects an int, got %s", name, nv_type_name(v));
        return 0;
    }
    return v.u.i;
}
double nv_bi_need_num(const char *name, NvVal v, const char *chk, int line) {
    if (v.tag == NV_INT) return (double)v.u.i;
    if (v.tag == NV_FLOAT) return v.u.f;
    nv_errorf(chk, line, "%s expects a number, got %s", name, nv_type_name(v));
    return 0.0;
}
NvArr *nv_bi_need_arr(const char *name, NvVal v, const char *chk, int line) {
    static NvArr empty = {0, 0, NULL};
    if (v.tag != NV_ARR) {
        nv_errorf(chk, line, "%s expects an array, got %s", name, nv_type_name(v));
        return &empty;
    }
    return v.u.a;
}
NvMap *nv_bi_need_map(const char *name, NvVal v, const char *chk, int line) {
    static NvMap empty = {0, 0, NULL, NULL};
    if (v.tag != NV_MAP) {
        nv_errorf(chk, line, "%s expects a map, got %s", name, nv_type_name(v));
        return &empty;
    }
    return v.u.m;
}

/* Unicode whitespace (White_Space property) */
int nv_is_ws_cp(int cp) {
    return cp == 0x20 || (cp >= 0x09 && cp <= 0x0D) || cp == 0x85 || cp == 0xA0 ||
           cp == 0x1680 || (cp >= 0x2000 && cp <= 0x200A) || cp == 0x2028 ||
           cp == 0x2029 || cp == 0x202F || cp == 0x205F || cp == 0x3000;
}
void nv_trim_bounds(const char *s, long len, long *out_start, long *out_end) {
    long start = 0, end = len;
    while (start < end) {
        long next;
        int cp = nv_utf8_decode((const unsigned char *)s, len, start, &next);
        if (!nv_is_ws_cp(cp)) break;
        start = next;
    }
    while (end > start) {
        long j = end - 1;
        while (j > start && ((unsigned char)s[j] & 0xC0) == 0x80) j--;
        long next;
        int cp = nv_utf8_decode((const unsigned char *)s, len, j, &next);
        if (!nv_is_ws_cp(cp)) break;
        end = j;
    }
    *out_start = start;
    *out_end = end;
}

int nv_parse_i64(const char *s, long len, long long *out) {
    long a, b;
    nv_trim_bounds(s, len, &a, &b);
    if (a >= b) return 0;
    int neg = 0;
    long i = a;
    if (s[i] == '+' || s[i] == '-') {
        neg = s[i] == '-';
        i++;
    }
    if (i >= b) return 0;
    unsigned long long acc = 0;
    unsigned long long limit = neg ? 9223372036854775808ULL : 9223372036854775807ULL;
    for (; i < b; i++) {
        char c = s[i];
        if (c < '0' || c > '9') return 0;
        unsigned d = (unsigned)(c - '0');
        if (acc > (limit - d) / 10) return 0;
        acc = acc * 10 + d;
    }
    if (neg) {
        if (acc == 9223372036854775808ULL) *out = (-9223372036854775807LL - 1);
        else *out = -(long long)acc;
    } else {
        *out = (long long)acc;
    }
    return 1;
}

int nv_parse_f64(const char *s, long len, double *out) {
    long a, b;
    nv_trim_bounds(s, len, &a, &b);
    if (a >= b) return 0;
    long k = a;
    if (s[k] == '+' || s[k] == '-') k++;
    if (k + 1 < b && s[k] == '0' && (s[k + 1] == 'x' || s[k + 1] == 'X')) return 0;
    long n = b - a;
    char *tmp = (char *)nv_alloc((size_t)n + 1);
    memcpy(tmp, s + a, (size_t)n);
    tmp[n] = '\0';
    if (strchr(tmp, '(') != NULL) { free(tmp); return 0; }
    char *endp = NULL;
    double v = strtod(tmp, &endp);
    int ok = (endp == tmp + n) && (endp != tmp);
    free(tmp);
    if (!ok) return 0;
    *out = v;
    return 1;
}

long nv_find_bytes(const char *hay, long hlen, const char *needle, long nlen) {
    if (nlen == 0) return 0;
    if (nlen > hlen) return -1;
    long last = hlen - nlen;
    for (long i = 0; i <= last; i++) {
        if (hay[i] == needle[0] && memcmp(hay + i, needle, (size_t)nlen) == 0)
            return i;
    }
    return -1;
}

/* ---- native builtins 0..=9 (mirror vm.rs) ---- */

/* print(...) -> nil */
NvVal nv_bi_print(int argc, NvVal *args, const char *chk, int line) {
    (void)chk; (void)line;
    NvBuf b;
    nv_buf_init(&b);
    for (int i = 0; i < argc; i++) {
        if (i > 0) nv_buf_putc(&b, ' ');
        nv_buf_display(&b, args[i]);
    }
    nv_buf_putc(&b, '\n');
    fwrite(b.data, 1, (size_t)b.len, stdout);
    return nv_nil();
}

/* len(x) */
NvVal nv_bi_len(int argc, NvVal *args, const char *chk, int line) {
    if (argc < 1) nv_errorf(chk, line, "len expects 1 argument");
    NvVal a = args[0];
    if (a.tag == NV_STR) return nv_int(nv_utf8_count(a.u.s->data, a.u.s->len));
    if (a.tag == NV_ARR) return nv_int(a.u.a->len);
    if (a.tag == NV_MAP) return nv_int(a.u.m->len);
    if (a.tag == NV_RANGE) {
        long long d = nv_wrap_sub(a.u.r.end, a.u.r.start);
        return nv_int(d > 0 ? d : 0);
    }
    nv_errorf(chk, line, "len expects string or array, got %s", nv_type_name(a));
    return nv_nil();
}

/* push(array, value) -> array */
NvVal nv_bi_push(int argc, NvVal *args, const char *chk, int line) {
    if (argc < 2) nv_errorf(chk, line, "push expects 2 arguments");
    if (args[0].tag != NV_ARR) {
        nv_errorf(chk, line, "push expects an array, got %s", nv_type_name(args[0]));
        return nv_nil();
    }
    nv_arr_push(args[0].u.a, args[1]);
    return args[0];
}

/* pop(array) -> last value */
NvVal nv_bi_pop(int argc, NvVal *args, const char *chk, int line) {
    if (argc < 1) nv_errorf(chk, line, "pop expects 1 argument");
    if (args[0].tag != NV_ARR) {
        nv_errorf(chk, line, "pop expects an array, got %s", nv_type_name(args[0]));
        return nv_nil();
    }
    NvArr *a = args[0].u.a;
    if (a->len == 0) {
        nv_errorf(chk, line, "pop from empty array");
        return nv_nil();
    }
    return a->items[--a->len];
}

/* str(x) -> string */
NvVal nv_bi_str(int argc, NvVal *args, const char *chk, int line) {
    if (argc < 1) nv_errorf(chk, line, "str expects 1 argument");
    return nv_val_str(nv_display(args[0]));
}

/* int(x) -> int */
NvVal nv_bi_int(int argc, NvVal *args, const char *chk, int line) {
    if (argc < 1) nv_errorf(chk, line, "int expects 1 argument");
    NvVal a = args[0];
    if (a.tag == NV_INT) return a;
    if (a.tag == NV_FLOAT) {
        double f = a.u.f;
        if (isnan(f)) return nv_int(0);
        if (f >= 9223372036854775808.0) return nv_int(9223372036854775807LL);
        if (f <= -9223372036854775808.0) return nv_int((-9223372036854775807LL - 1));
        return nv_int((long long)f);
    }
    if (a.tag == NV_BOOL) return nv_int(a.u.b ? 1 : 0);
    if (a.tag == NV_STR) {
        long long r;
        if (nv_parse_i64(a.u.s->data, a.u.s->len, &r)) return nv_int(r);
        NvBuf b;
        nv_buf_init(&b);
        nv_buf_puts(&b, "cannot convert '");
        nv_buf_putn(&b, a.u.s->data, a.u.s->len);
        nv_buf_puts(&b, "' to int");
        nv_error_str(chk, line, nv_buf_finish(&b));
    }
    if (a.tag == NV_NIL) return nv_int(0);
    nv_errorf(chk, line, "cannot convert %s to int", nv_type_name(a));
    return nv_nil();
}

/* float(x) -> float */
NvVal nv_bi_float(int argc, NvVal *args, const char *chk, int line) {
    if (argc < 1) nv_errorf(chk, line, "float expects 1 argument");
    NvVal a = args[0];
    if (a.tag == NV_FLOAT) return a;
    if (a.tag == NV_INT) return nv_float((double)a.u.i);
    if (a.tag == NV_BOOL) return nv_float(a.u.b ? 1.0 : 0.0);
    if (a.tag == NV_STR) {
        double r;
        if (nv_parse_f64(a.u.s->data, a.u.s->len, &r)) return nv_float(r);
        NvBuf b;
        nv_buf_init(&b);
        nv_buf_puts(&b, "cannot convert '");
        nv_buf_putn(&b, a.u.s->data, a.u.s->len);
        nv_buf_puts(&b, "' to float");
        nv_error_str(chk, line, nv_buf_finish(&b));
    }
    nv_errorf(chk, line, "cannot convert %s to float", nv_type_name(a));
    return nv_nil();
}

/* type(x) -> string */
NvVal nv_bi_type(int argc, NvVal *args, const char *chk, int line) {
    if (argc < 1) nv_errorf(chk, line, "type expects 1 argument");
    return nv_str_from_cstr(nv_type_name(args[0]));
}

/* assert(cond, msg?) -> nil */
NvVal nv_bi_assert(int argc, NvVal *args, const char *chk, int line) {
    if (argc < 1) nv_errorf(chk, line, "assert expects at least 1 argument");
    if (nv_truthy(args[0])) return nv_nil();
    NvBuf b;
    nv_buf_init(&b);
    nv_buf_puts(&b, "assertion failed");
    if (argc >= 2) {
        nv_buf_puts(&b, ": ");
        nv_buf_display(&b, args[1]);
    }
    nv_error_str(chk, line, nv_buf_finish(&b));
    return nv_nil();
}

/* range(a, b) -> a..b */
NvVal nv_bi_range(int argc, NvVal *args, const char *chk, int line) {
    if (argc < 2) nv_errorf(chk, line, "range expects 2 arguments");
    if (args[0].tag == NV_INT && args[1].tag == NV_INT) {
        NvVal v;
        v.tag = NV_RANGE;
        v.u.r.start = args[0].u.i;
        v.u.r.end = args[1].u.i;
        return v;
    }
    nv_errorf(chk, line, "range expects two ints");
    return nv_nil();
}

/* ---- stdlib builtins 10..=41 (mirror builtins.rs) ---- */

NvVal nv_bi_split(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("split", argc, 2, chk, line);
    NvStr *s = nv_bi_need_str("split", args[0], chk, line);
    NvStr *sep = nv_bi_need_str("split", args[1], chk, line);
    if (sep->len == 0) {
        nv_errorf(chk, line, "split expects a non-empty separator");
        return nv_nil();
    }
    NvArr *out = nv_arr_new(4);
    long start = 0;
    long i = 0;
    while (i + sep->len <= s->len) {
        if (memcmp(s->data + i, sep->data, (size_t)sep->len) == 0) {
            nv_arr_push(out, nv_val_str(nv_str_new(s->data + start, i - start)));
            i += sep->len;
            start = i;
        } else {
            i++;
        }
    }
    nv_arr_push(out, nv_val_str(nv_str_new(s->data + start, s->len - start)));
    return nv_val_arr(out);
}

NvVal nv_bi_join(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("join", argc, 2, chk, line);
    NvArr *arr = nv_bi_need_arr("join", args[0], chk, line);
    NvStr *sep = nv_bi_need_str("join", args[1], chk, line);
    NvBuf b;
    nv_buf_init(&b);
    for (long i = 0; i < arr->len; i++) {
        if (i > 0) nv_buf_putn(&b, sep->data, sep->len);
        nv_buf_display(&b, arr->items[i]);
    }
    return nv_val_str(nv_buf_finish(&b));
}

NvVal nv_bi_upper(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("upper", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("upper", args[0], chk, line);
    NvBuf b;
    nv_buf_init(&b);
    long i = 0;
    while (i < s->len) {
        long next;
        int cp = nv_utf8_decode((const unsigned char *)s->data, s->len, i, &next);
        if (cp >= 'a' && cp <= 'z') cp -= 32;
        else if (cp >= 0xE0 && cp <= 0xF6) cp -= 0x20;
        else if (cp >= 0xF8 && cp <= 0xFE) cp -= 0x20;
        else if (cp == 0xFF) cp = 0x178;
        else if (cp == 0xDF) { nv_buf_putn(&b, "SS", 2); i = next; continue; }
        char out[4];
        long n = nv_utf8_encode(cp, out);
        nv_buf_putn(&b, out, n);
        i = next;
    }
    return nv_val_str(nv_buf_finish(&b));
}

NvVal nv_bi_lower(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("lower", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("lower", args[0], chk, line);
    NvBuf b;
    nv_buf_init(&b);
    long i = 0;
    while (i < s->len) {
        long next;
        int cp = nv_utf8_decode((const unsigned char *)s->data, s->len, i, &next);
        if (cp >= 'A' && cp <= 'Z') cp += 32;
        else if (cp >= 0xC0 && cp <= 0xD6) cp += 32;
        else if (cp >= 0xD8 && cp <= 0xDE) cp += 32;
        else if (cp == 0x178) cp = 0xFF;
        char out[4];
        long n = nv_utf8_encode(cp, out);
        nv_buf_putn(&b, out, n);
        i = next;
    }
    return nv_val_str(nv_buf_finish(&b));
}

NvVal nv_bi_trim(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("trim", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("trim", args[0], chk, line);
    long a, b;
    nv_trim_bounds(s->data, s->len, &a, &b);
    return nv_val_str(nv_str_new(s->data + a, b - a));
}

NvVal nv_bi_replace(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("replace", argc, 3, chk, line);
    NvStr *s = nv_bi_need_str("replace", args[0], chk, line);
    NvStr *from = nv_bi_need_str("replace", args[1], chk, line);
    NvStr *to = nv_bi_need_str("replace", args[2], chk, line);
    NvBuf b;
    nv_buf_init(&b);
    if (from->len == 0) {
        long pos = 0;
        for (;;) {
            nv_buf_putn(&b, to->data, to->len);
            if (pos >= s->len) break;
            long next;
            nv_utf8_decode((const unsigned char *)s->data, s->len, pos, &next);
            nv_buf_putn(&b, s->data + pos, next - pos);
            pos = next;
        }
        return nv_val_str(nv_buf_finish(&b));
    }
    long i = 0, start = 0;
    while (i + from->len <= s->len) {
        if (memcmp(s->data + i, from->data, (size_t)from->len) == 0) {
            nv_buf_putn(&b, s->data + start, i - start);
            nv_buf_putn(&b, to->data, to->len);
            i += from->len;
            start = i;
        } else {
            i++;
        }
    }
    nv_buf_putn(&b, s->data + start, s->len - start);
    return nv_val_str(nv_buf_finish(&b));
}

NvVal nv_bi_contains(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("contains", argc, 2, chk, line);
    if (args[0].tag == NV_STR) {
        NvStr *needle = nv_bi_need_str("contains", args[1], chk, line);
        NvStr *hay = args[0].u.s;
        return nv_bool(nv_find_bytes(hay->data, hay->len, needle->data, needle->len) >= 0);
    }
    if (args[0].tag == NV_ARR) {
        NvArr *a = args[0].u.a;
        for (long i = 0; i < a->len; i++)
            if (nv_eq(a->items[i], args[1])) return nv_bool(1);
        return nv_bool(0);
    }
    nv_errorf(chk, line, "contains expects a string or array, got %s", nv_type_name(args[0]));
    return nv_nil();
}

NvVal nv_bi_starts_with(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("starts_with", argc, 2, chk, line);
    NvStr *s = nv_bi_need_str("starts_with", args[0], chk, line);
    NvStr *p = nv_bi_need_str("starts_with", args[1], chk, line);
    int ok = p->len <= s->len && (p->len == 0 || memcmp(s->data, p->data, (size_t)p->len) == 0);
    return nv_bool(ok);
}

NvVal nv_bi_ends_with(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("ends_with", argc, 2, chk, line);
    NvStr *s = nv_bi_need_str("ends_with", args[0], chk, line);
    NvStr *p = nv_bi_need_str("ends_with", args[1], chk, line);
    int ok = p->len <= s->len &&
             (p->len == 0 || memcmp(s->data + (s->len - p->len), p->data, (size_t)p->len) == 0);
    return nv_bool(ok);
}

NvVal nv_bi_index_of(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("index_of", argc, 2, chk, line);
    if (args[0].tag == NV_STR) {
        NvStr *needle = nv_bi_need_str("index_of", args[1], chk, line);
        NvStr *hay = args[0].u.s;
        long b = nv_find_bytes(hay->data, hay->len, needle->data, needle->len);
        if (b < 0) return nv_int(-1);
        return nv_int(nv_utf8_count(hay->data, b));
    }
    if (args[0].tag == NV_ARR) {
        NvArr *a = args[0].u.a;
        for (long i = 0; i < a->len; i++)
            if (nv_eq(a->items[i], args[1])) return nv_int(i);
        return nv_int(-1);
    }
    nv_errorf(chk, line, "index_of expects a string or array, got %s", nv_type_name(args[0]));
    return nv_nil();
}

NvVal nv_bi_substr(int argc, NvVal *args, const char *chk, int line) {
    if (argc != 2 && argc != 3)
        nv_errorf(chk, line, "substr expects 2 or 3 argument(s)");
    NvStr *s = nv_bi_need_str("substr", args[0], chk, line);
    long long start = nv_bi_need_int("substr", args[1], chk, line);
    int has_len = 0;
    long long l = 0;
    if (argc == 3) {
        l = nv_bi_need_int("substr", args[2], chk, line);
        has_len = 1;
    }
    long long n = nv_utf8_count(s->data, s->len);
    long long raw = start < 0 ? nv_sat_add(n, start) : start;
    long long si = nv_clamp(raw, 0, n);
    long long ei;
    if (!has_len) {
        ei = n;
    } else {
        if (l < 0) return nv_val_str(nv_str_new("", 0));
        ei = nv_sat_add(si, l);
        if (ei > n) ei = n;
    }
    long b0 = nv_utf8_byte_of_char(s->data, s->len, (long)si);
    long b1 = nv_utf8_byte_of_char(s->data, s->len, (long)ei);
    return nv_val_str(nv_str_new(s->data + b0, b1 - b0));
}

NvVal nv_bi_chars(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("chars", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("chars", args[0], chk, line);
    NvArr *out = nv_arr_new(8);
    long i = 0;
    while (i < s->len) {
        long next;
        nv_utf8_decode((const unsigned char *)s->data, s->len, i, &next);
        nv_arr_push(out, nv_val_str(nv_str_new(s->data + i, next - i)));
        i = next;
    }
    return nv_val_arr(out);
}

NvVal nv_bi_ord(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("ord", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("ord", args[0], chk, line);
    if (s->len == 0) nv_errorf(chk, line, "ord expects a non-empty string");
    long next;
    int cp = nv_utf8_decode((const unsigned char *)s->data, s->len, 0, &next);
    return nv_int(cp);
}

NvVal nv_bi_chr(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("chr", argc, 1, chk, line);
    long long n = nv_bi_need_int("chr", args[0], chk, line);
    if (n < 0 || n > 0x10FFFF || (n >= 0xD800 && n <= 0xDFFF)) {
        nv_errorf(chk, line, "chr expects a valid Unicode codepoint, got %lld", n);
        return nv_nil();
    }
    char out[4];
    long k = nv_utf8_encode((int)n, out);
    return nv_val_str(nv_str_new(out, k));
}

NvVal nv_bi_repeat(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("repeat", argc, 2, chk, line);
    NvStr *s = nv_bi_need_str("repeat", args[0], chk, line);
    long long n = nv_bi_need_int("repeat", args[1], chk, line);
    if (n < 0) {
        nv_errorf(chk, line, "repeat expects a non-negative count, got %lld", n);
        return nv_nil();
    }
    if (n == 0 || s->len == 0) return nv_val_str(nv_str_new("", 0));
    if (n > 9223372036854775807LL / s->len) nv_die("out of memory");
    long total = (long)(s->len * (long)n);
    NvStr *out = (NvStr *)nv_alloc(sizeof(NvStr));
    out->data = (char *)nv_alloc((size_t)total + 1);
    for (long long k = 0; k < n; k++)
        memcpy(out->data + (long)(k * s->len), s->data, (size_t)s->len);
    out->data[total] = '\0';
    out->len = total;
    return nv_val_str(out);
}

NvVal nv_bi_lines(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("lines", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("lines", args[0], chk, line);
    NvArr *out = nv_arr_new(4);
    if (s->len == 0) return nv_val_arr(out);
    long end = s->len;
    if (s->data[end - 1] == '\n') end--;
    long start = 0;
    for (long i = 0; i < end; i++) {
        if (s->data[i] == '\n') {
            long pe = i;
            if (pe > start && s->data[pe - 1] == '\r') pe--;
            nv_arr_push(out, nv_val_str(nv_str_new(s->data + start, pe - start)));
            start = i + 1;
        }
    }
    long pe = end;
    if (pe > start && s->data[pe - 1] == '\r') pe--;
    nv_arr_push(out, nv_val_str(nv_str_new(s->data + start, pe - start)));
    return nv_val_arr(out);
}

void nv_slice_bounds(long long n, long long start, int has_end, long long end,
                     long long *pa, long long *pb) {
    long long raw_start = start < 0 ? nv_sat_add(n, start) : start;
    long long a = nv_clamp(raw_start, 0, n);
    long long raw_end;
    if (!has_end) raw_end = n;
    else raw_end = end < 0 ? nv_sat_add(n, end) : end;
    long long b = nv_clamp(raw_end, 0, n);
    if (b < a) b = a;
    *pa = a;
    *pb = b;
}

NvVal nv_bi_slice(int argc, NvVal *args, const char *chk, int line) {
    if (argc != 2 && argc != 3)
        nv_errorf(chk, line, "slice expects 2 or 3 argument(s)");
    int is_str = args[0].tag == NV_STR;
    int is_arr = args[0].tag == NV_ARR;
    if (!is_str && !is_arr) {
        nv_errorf(chk, line, "slice expects a string or array, got %s", nv_type_name(args[0]));
        return nv_nil();
    }
    long long start = nv_bi_need_int("slice", args[1], chk, line);
    int has_end = 0;
    long long end = 0;
    if (argc == 3) {
        end = nv_bi_need_int("slice", args[2], chk, line);
        has_end = 1;
    }
    if (is_str) {
        NvStr *s = args[0].u.s;
        long long n = nv_utf8_count(s->data, s->len);
        long long a, b;
        nv_slice_bounds(n, start, has_end, end, &a, &b);
        long b0 = nv_utf8_byte_of_char(s->data, s->len, (long)a);
        long b1 = nv_utf8_byte_of_char(s->data, s->len, (long)b);
        return nv_val_str(nv_str_new(s->data + b0, b1 - b0));
    } else {
        NvArr *arr = args[0].u.a;
        long long a, b;
        nv_slice_bounds(arr->len, start, has_end, end, &a, &b);
        NvArr *out = nv_arr_new((long)(b - a));
        for (long long k = a; k < b; k++) nv_arr_push(out, arr->items[k]);
        return nv_val_arr(out);
    }
}

double nv_as_num(NvVal v) {
    if (v.tag == NV_INT) return (double)v.u.i;
    if (v.tag == NV_FLOAT) return v.u.f;
    return 0.0;
}
int nv_str_cmp(NvVal a, NvVal b) {
    NvStr *x = a.u.s;
    NvStr *y = b.u.s;
    long n = x->len < y->len ? x->len : y->len;
    int c = n > 0 ? memcmp(x->data, y->data, (size_t)n) : 0;
    if (c != 0) return c < 0 ? -1 : 1;
    return x->len < y->len ? -1 : (x->len > y->len ? 1 : 0);
}
void nv_merge_sort(NvVal *a, NvVal *tmp, long lo, long hi, int by_str) {
    if (hi - lo <= 1) return;
    long mid = lo + (hi - lo) / 2;
    nv_merge_sort(a, tmp, lo, mid, by_str);
    nv_merge_sort(a, tmp, mid, hi, by_str);
    long i = lo, j = mid, k = lo;
    while (i < mid && j < hi) {
        int take_i;
        if (by_str) take_i = nv_str_cmp(a[i], a[j]) <= 0;
        else take_i = nv_f64_total_cmp(nv_as_num(a[i]), nv_as_num(a[j])) <= 0;
        tmp[k++] = take_i ? a[i++] : a[j++];
    }
    while (i < mid) tmp[k++] = a[i++];
    while (j < hi) tmp[k++] = a[j++];
    memcpy(a + lo, tmp + lo, sizeof(NvVal) * (size_t)(hi - lo));
}

NvVal nv_bi_sort(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("sort", argc, 1, chk, line);
    NvArr *arr = nv_bi_need_arr("sort", args[0], chk, line);
    int all_num = 1;
    for (long i = 0; i < arr->len; i++) {
        if (arr->items[i].tag != NV_INT && arr->items[i].tag != NV_FLOAT) {
            all_num = 0;
            break;
        }
    }
    int all_str = !all_num;
    if (all_str) {
        for (long i = 0; i < arr->len; i++) {
            if (arr->items[i].tag != NV_STR) {
                all_str = 0;
                break;
            }
        }
    }
    if (!all_num && !all_str) {
        nv_errorf(chk, line, "sort expects all numbers or all strings");
        return args[0];
    }
    if (arr->len > 1) {
        NvVal *tmp = (NvVal *)nv_alloc(sizeof(NvVal) * (size_t)arr->len);
        nv_merge_sort(arr->items, tmp, 0, arr->len, all_str);
        free(tmp);
    }
    return args[0];
}

NvVal nv_bi_reverse(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("reverse", argc, 1, chk, line);
    if (args[0].tag == NV_STR) {
        NvStr *s = args[0].u.s;
        NvBuf b;
        nv_buf_init(&b);
        long i = s->len;
        while (i > 0) {
            long j = i - 1;
            while (j > 0 && ((unsigned char)s->data[j] & 0xC0) == 0x80) j--;
            nv_buf_putn(&b, s->data + j, i - j);
            i = j;
        }
        return nv_val_str(nv_buf_finish(&b));
    }
    if (args[0].tag == NV_ARR) {
        NvArr *a = args[0].u.a;
        NvArr *out = nv_arr_new(a->len);
        for (long i = a->len - 1; i >= 0; i--) nv_arr_push(out, a->items[i]);
        return nv_val_arr(out);
    }
    nv_errorf(chk, line, "reverse expects a string or array, got %s", nv_type_name(args[0]));
    return nv_nil();
}

NvVal nv_bi_sum(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("sum", argc, 1, chk, line);
    NvArr *arr = nv_bi_need_arr("sum", args[0], chk, line);
    int any_float = 0;
    long long isum = 0;
    double fsum = 0.0;
    for (long k = 0; k < arr->len; k++) {
        NvVal it = arr->items[k];
        if (it.tag == NV_INT) {
            isum = nv_wrap_add(isum, it.u.i);
            fsum += (double)it.u.i;
        } else if (it.tag == NV_FLOAT) {
            any_float = 1;
            fsum += it.u.f;
        } else {
            nv_errorf(chk, line, "sum expects an array of numbers, got %s", nv_type_name(it));
            return nv_nil();
        }
    }
    return any_float ? nv_float(fsum) : nv_int(isum);
}

NvVal nv_bi_find(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("find", argc, 2, chk, line);
    NvArr *arr = nv_bi_need_arr("find", args[0], chk, line);
    for (long i = 0; i < arr->len; i++)
        if (nv_eq(arr->items[i], args[1])) return nv_int(i);
    return nv_int(-1);
}

NvVal nv_bi_abs(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("abs", argc, 1, chk, line);
    if (args[0].tag == NV_INT) {
        long long i = args[0].u.i;
        if (i < 0) i = (long long)(0ULL - (unsigned long long)i);
        return nv_int(i);
    }
    if (args[0].tag == NV_FLOAT) return nv_float(fabs(args[0].u.f));
    nv_errorf(chk, line, "abs expects a number, got %s", nv_type_name(args[0]));
    return nv_nil();
}

NvVal nv_minmax(const char *name, int argc, NvVal *args, int want_min,
                const char *chk, int line) {
    if (argc != 1 && argc != 2)
        nv_errorf(chk, line, "%s expects 1 or 2 argument(s)", name);
    if (argc == 2) {
        double fa = nv_bi_need_num(name, args[0], chk, line);
        double fb = nv_bi_need_num(name, args[1], chk, line);
        if (args[0].tag == NV_INT && args[1].tag == NV_INT) {
            long long ia = args[0].u.i, ib = args[1].u.i;
            long long r = want_min ? (ia < ib ? ia : ib) : (ia > ib ? ia : ib);
            return nv_int(r);
        }
        int ord = nv_f64_total_cmp(fa, fb);
        int pick_a = want_min ? (ord <= 0) : (ord >= 0);
        return nv_float(pick_a ? fa : fb);
    }
    NvArr *arr = nv_bi_need_arr(name, args[0], chk, line);
    if (arr->len == 0) {
        nv_errorf(chk, line, "%s expects a non-empty array", name);
        return nv_nil();
    }
    int all_int = 1;
    for (long k = 0; k < arr->len; k++) {
        if (arr->items[k].tag != NV_INT && arr->items[k].tag != NV_FLOAT) {
            nv_errorf(chk, line, "%s expects a number, got %s", name, nv_type_name(arr->items[k]));
            return nv_nil();
        }
        if (arr->items[k].tag != NV_INT) all_int = 0;
    }
    double best = nv_as_num(arr->items[0]);
    NvVal best_val = arr->items[0];
    for (long k = 1; k < arr->len; k++) {
        double x = nv_as_num(arr->items[k]);
        int ord = nv_f64_total_cmp(x, best);
        int better = want_min ? (ord < 0) : (ord > 0);
        if (better) {
            best = x;
            best_val = arr->items[k];
        }
    }
    if (all_int) return nv_int(best_val.u.i);
    return nv_float(best);
}
NvVal nv_bi_min(int argc, NvVal *args, const char *chk, int line) {
    return nv_minmax("min", argc, args, 1, chk, line);
}
NvVal nv_bi_max(int argc, NvVal *args, const char *chk, int line) {
    return nv_minmax("max", argc, args, 0, chk, line);
}

NvVal nv_float_unary(const char *name, int argc, NvVal *args, double (*op)(double),
                     const char *chk, int line) {
    nv_bi_arity(name, argc, 1, chk, line);
    double x = nv_bi_need_num(name, args[0], chk, line);
    return nv_float(op(x));
}
NvVal nv_bi_floor(int argc, NvVal *args, const char *chk, int line) {
    return nv_float_unary("floor", argc, args, floor, chk, line);
}
NvVal nv_bi_ceil(int argc, NvVal *args, const char *chk, int line) {
    return nv_float_unary("ceil", argc, args, ceil, chk, line);
}
NvVal nv_bi_round(int argc, NvVal *args, const char *chk, int line) {
    return nv_float_unary("round", argc, args, round, chk, line);
}

NvVal nv_bi_sqrt(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("sqrt", argc, 1, chk, line);
    double x = nv_bi_need_num("sqrt", args[0], chk, line);
    if (x < 0.0) {
        nv_errorf(chk, line, "sqrt of negative number");
        return nv_nil();
    }
    return nv_float(sqrt(x));
}

NvVal nv_bi_pow(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("pow", argc, 2, chk, line);
    double fa = nv_bi_need_num("pow", args[0], chk, line);
    double fb = nv_bi_need_num("pow", args[1], chk, line);
    if (args[0].tag == NV_INT && args[1].tag == NV_INT) {
        long long ib = args[1].u.i;
        if (ib >= 0) {
            unsigned int e = (unsigned int)(unsigned long long)ib;
            return nv_int(nv_wrap_pow(args[0].u.i, e));
        }
    }
    return nv_float(pow(fa, fb));
}

NvVal nv_bi_time_ms(int argc, NvVal *args, const char *chk, int line) {
    (void)args;
    nv_bi_arity("time_ms", argc, 0, chk, line);
#ifdef _WIN32
    struct _timeb tb;
    _ftime(&tb);
    return nv_int((long long)tb.time * 1000LL + (long long)tb.millitm);
#else
    struct timeval tv;
    gettimeofday(&tv, NULL);
    return nv_int((long long)tv.tv_sec * 1000LL + (long long)(tv.tv_usec / 1000));
#endif
}

NvVal nv_bi_eprint(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("eprint", argc, 1, chk, line);
    NvStr *d = nv_display(args[0]);
    fwrite(d->data, 1, (size_t)d->len, stderr);
    fputc('\n', stderr);
    return nv_nil();
}

NvVal nv_bi_env(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("env", argc, 1, chk, line);
    NvStr *name = nv_bi_need_str("env", args[0], chk, line);
    char *tmp = (char *)nv_alloc((size_t)name->len + 1);
    memcpy(tmp, name->data, (size_t)name->len);
    tmp[name->len] = '\0';
    const char *v = getenv(tmp);
    free(tmp);
    if (!v) return nv_nil();
    return nv_str_from_cstr(v);
}

/* ---- map builtins (mirror builtins_map.rs) ---- */
NvVal nv_bi_map(int argc, NvVal *args, const char *chk, int line) {
    if (argc == 0) return nv_map_new();
    if (argc != 1) nv_errorf(chk, line, "map expects 0 or 1 argument(s)");
    if (args[0].tag != NV_ARR) {
        nv_errorf(chk, line, "map expects an array, got %s", nv_type_name(args[0]));
        return nv_nil();
    }
    NvArr *a = args[0].u.a;
    if (a->len % 2 != 0) {
        nv_errorf(chk, line,
                  "map: expected an even number of elements (key/value pairs), got %ld", a->len);
        return nv_nil();
    }
    NvVal m = nv_map_new();
    for (long k = 0; k + 1 < a->len; k += 2) nv_map_set(m.u.m, a->items[k], a->items[k + 1]);
    return m;
}
NvVal nv_bi_keys(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("keys", argc, 1, chk, line);
    NvMap *m = nv_bi_need_map("keys", args[0], chk, line);
    NvArr *out = nv_arr_new(m->len);
    for (long k = 0; k < m->len; k++) nv_arr_push(out, m->keys[k]);
    return nv_val_arr(out);
}
NvVal nv_bi_values(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("values", argc, 1, chk, line);
    NvMap *m = nv_bi_need_map("values", args[0], chk, line);
    NvArr *out = nv_arr_new(m->len);
    for (long k = 0; k < m->len; k++) nv_arr_push(out, m->vals[k]);
    return nv_val_arr(out);
}
NvVal nv_bi_has(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("has", argc, 2, chk, line);
    NvMap *m = nv_bi_need_map("has", args[0], chk, line);
    int found = 0;
    (void)nv_map_get(m, args[1], &found);
    return nv_bool(found);
}
NvVal nv_bi_del(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("del", argc, 2, chk, line);
    NvMap *m = nv_bi_need_map("del", args[0], chk, line);
    return nv_bool(nv_map_del(m, args[1]));
}
NvVal nv_bi_get(int argc, NvVal *args, const char *chk, int line) {
    if (argc != 2 && argc != 3) nv_errorf(chk, line, "get expects 2 or 3 argument(s)");
    NvMap *m = nv_bi_need_map("get", args[0], chk, line);
    int found = 0;
    NvVal v = nv_map_get(m, args[1], &found);
    if (found) return v;
    return argc == 3 ? args[2] : nv_nil();
}

/* ---- encode builtins (mirror builtins_encode.rs) ---- */
void nv_enc_arity_range(const char *name, int argc, int lo, int hi, const char *chk, int line) {
    if (argc < lo || argc > hi)
        nv_errorf(chk, line, "%s expects %d or %d argument(s)", name, lo, hi);
}
/* Unicode predicates: exact for ASCII and Latin-1 and the main ranges of
   common scripts; Rust uses the full Unicode tables. */
int nv_cp_is_numeric(int cp) {
    if (cp >= '0' && cp <= '9') return 1;
    if (cp == 0xB2 || cp == 0xB3 || cp == 0xB9) return 1;   /* 2 3 1 superscripts */
    if (cp >= 0xBC && cp <= 0xBE) return 1;                 /* fractions */
    if (cp >= 0x660 && cp <= 0x669) return 1;               /* Arabic-Indic digits */
    if (cp >= 0x6F0 && cp <= 0x6F9) return 1;               /* Extended Arabic-Indic */
    if (cp >= 0x966 && cp <= 0x96F) return 1;               /* Devanagari */
    if (cp >= 0xE50 && cp <= 0xE59) return 1;               /* Thai */
    if (cp >= 0xFF10 && cp <= 0xFF19) return 1;             /* Fullwidth */
    return 0;
}
int nv_cp_is_alpha(int cp) {
    if ((cp >= 'a' && cp <= 'z') || (cp >= 'A' && cp <= 'Z')) return 1;
    if (cp == 0xAA || cp == 0xB5 || cp == 0xBA) return 1;
    if (cp >= 0xC0 && cp <= 0xD6) return 1;
    if (cp >= 0xD8 && cp <= 0xF6) return 1;
    if (cp >= 0xF8 && cp <= 0x2AF) return 1;                /* Latin-1 letters, IPA */
    if (cp >= 0x370 && cp <= 0x3FF) return 1;               /* Greek */
    if (cp >= 0x400 && cp <= 0x4FF) return 1;               /* Cyrillic */
    if (cp >= 0x531 && cp <= 0x58F) return 1;               /* Armenian */
    if (cp >= 0x5D0 && cp <= 0x5EA) return 1;               /* Hebrew */
    if (cp >= 0x620 && cp <= 0x64A) return 1;               /* Arabic */
    if (cp >= 0x900 && cp <= 0x97F) return 1;               /* Devanagari */
    if (cp >= 0x1E00 && cp <= 0x1FFF) return 1;             /* Latin extended additional */
    if (cp >= 0x3040 && cp <= 0x30FF) return 1;             /* Kana */
    if (cp >= 0x4E00 && cp <= 0x9FFF) return 1;             /* Han */
    if (cp >= 0xAC00 && cp <= 0xD7A3) return 1;             /* Hangul */
    return 0;
}
int nv_cp_is_upper(int cp) {
    if (cp >= 'A' && cp <= 'Z') return 1;
    if (cp >= 0xC0 && cp <= 0xD6) return 1;
    if (cp >= 0xD8 && cp <= 0xDE) return 1;
    if (cp == 0x178) return 1;
    if (cp >= 0x391 && cp <= 0x3A9 && cp != 0x3A2) return 1;
    if (cp >= 0x400 && cp <= 0x42F) return 1;
    return 0;
}
int nv_cp_is_lower(int cp) {
    if (cp >= 'a' && cp <= 'z') return 1;
    if (cp == 0xDF) return 1;
    if (cp >= 0xE0 && cp <= 0xF6) return 1;
    if (cp >= 0xF8 && cp <= 0xFF) return 1;
    if (cp >= 0x3B1 && cp <= 0x3C9) return 1;
    if (cp >= 0x430 && cp <= 0x45F) return 1;
    return 0;
}
/* Full uppercase mapping of one codepoint (may expand, e.g. sharp s -> SS). */
long nv_cp_upper_full(int cp, char *out) {
    if (cp == 0xDF) { out[0] = 'S'; out[1] = 'S'; return 2; }
    if (cp >= 'a' && cp <= 'z') return nv_utf8_encode(cp - 32, out);
    if (cp >= 0xE0 && cp <= 0xF6) return nv_utf8_encode(cp - 0x20, out);
    if (cp >= 0xF8 && cp <= 0xFE) return nv_utf8_encode(cp - 0x20, out);
    if (cp == 0xFF) return nv_utf8_encode(0x178, out);
    if (cp >= 0x3B1 && cp <= 0x3C9) return nv_utf8_encode(cp - 0x20, out);
    if (cp >= 0x430 && cp <= 0x44F) return nv_utf8_encode(cp - 0x20, out);
    if (cp >= 0x450 && cp <= 0x45F) return nv_utf8_encode(cp - 0x50, out);
    return nv_utf8_encode(cp, out);
}
/* Full lowercase mapping of one codepoint. */
long nv_cp_lower_full(int cp, char *out) {
    if (cp >= 'A' && cp <= 'Z') return nv_utf8_encode(cp + 32, out);
    if (cp >= 0xC0 && cp <= 0xD6) return nv_utf8_encode(cp + 0x20, out);
    if (cp >= 0xD8 && cp <= 0xDE) return nv_utf8_encode(cp + 0x20, out);
    if (cp == 0x178) return nv_utf8_encode(0xFF, out);
    if (cp >= 0x391 && cp <= 0x3A9) return nv_utf8_encode(cp + 0x20, out);
    if (cp >= 0x410 && cp <= 0x42F) return nv_utf8_encode(cp + 0x20, out);
    if (cp >= 0x400 && cp <= 0x40F) return nv_utf8_encode(cp + 0x50, out);
    return nv_utf8_encode(cp, out);
}
/* Strict UTF-8 validity, like Rust's String::from_utf8. */
int nv_utf8_valid(const char *s, long len) {
    long i = 0;
    while (i < len) {
        unsigned char c = (unsigned char)s[i];
        if (c < 0x80) { i++; continue; }
        int extra, cp;
        if ((c & 0xE0) == 0xC0) { cp = c & 0x1F; extra = 1; }
        else if ((c & 0xF0) == 0xE0) { cp = c & 0x0F; extra = 2; }
        else if ((c & 0xF8) == 0xF0) { cp = c & 0x07; extra = 3; }
        else return 0;
        if (i + extra >= len) return 0;
        for (int k = 1; k <= extra; k++) {
            unsigned char cc = (unsigned char)s[i + k];
            if ((cc & 0xC0) != 0x80) return 0;
            cp = (cp << 6) | (cc & 0x3F);
        }
        if (extra == 1 && cp < 0x80) return 0;
        if (extra == 2 && cp < 0x800) return 0;
        if (extra == 3 && cp < 0x10000) return 0;
        if (cp >= 0xD800 && cp <= 0xDFFF) return 0;
        if (cp > 0x10FFFF) return 0;
        i += extra + 1;
    }
    return 1;
}
const char nv_b64_alpha[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const char nv_hex_lower[] = "0123456789abcdef";
const char nv_hex_upper[] = "0123456789ABCDEF";

NvVal nv_bi_split_whitespace(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("split_whitespace", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("split_whitespace", args[0], chk, line);
    NvArr *a = nv_arr_new(4);
    long i = 0, start = 0;
    int in = 0;
    while (i < s->len) {
        long next;
        int cp = nv_utf8_decode((const unsigned char *)s->data, s->len, i, &next);
        if (nv_is_ws_cp(cp)) {
            if (in) { nv_arr_push(a, nv_str_lit(s->data + start, i - start)); in = 0; }
        } else if (!in) { in = 1; start = i; }
        i = next;
    }
    if (in) nv_arr_push(a, nv_str_lit(s->data + start, s->len - start));
    return nv_val_arr(a);
}

NvVal nv_bi_split_once(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("split_once", argc, 2, chk, line);
    NvStr *s = nv_bi_need_str("split_once", args[0], chk, line);
    NvStr *sep = nv_bi_need_str("split_once", args[1], chk, line);
    if (sep->len == 0) {
        nv_errorf(chk, line, "split_once expects a non-empty separator");
        return nv_nil();
    }
    long idx = nv_find_bytes(s->data, s->len, sep->data, sep->len);
    if (idx < 0) return nv_nil();
    NvVal items[2];
    items[0] = nv_str_lit(s->data, idx);
    items[1] = nv_str_lit(s->data + idx + sep->len, s->len - idx - sep->len);
    return nv_array_from(2, items);
}

NvVal nv_bi_trim_start(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("trim_start", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("trim_start", args[0], chk, line);
    long a, b;
    nv_trim_bounds(s->data, s->len, &a, &b);
    return nv_val_str(nv_str_new(s->data + a, s->len - a));
}

NvVal nv_bi_trim_end(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("trim_end", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("trim_end", args[0], chk, line);
    long a, b;
    nv_trim_bounds(s->data, s->len, &a, &b);
    return nv_val_str(nv_str_new(s->data, b));
}

NvVal nv_enc_pad(const char *name, int argc, NvVal *args, int left, const char *chk, int line) {
    nv_enc_arity_range(name, argc, 2, 3, chk, line);
    NvStr *s = nv_bi_need_str(name, args[0], chk, line);
    long long width = nv_bi_need_int(name, args[1], chk, line);
    NvStr *pad;
    if (argc == 3) {
        pad = nv_bi_need_str(name, args[2], chk, line);
    } else {
        static NvStr sp = {1, (char *)" "};
        pad = &sp;
    }
    if (pad->len == 0) {
        nv_errorf(chk, line, "%s expects a non-empty pad string", name);
        return nv_nil();
    }
    long len = nv_utf8_count(s->data, s->len);
    if (width <= (long long)len) return nv_val_str(nv_str_new(s->data, s->len));
    long long deficit = width - (long long)len;
    NvBuf b;
    nv_buf_init(&b);
    if (!left) nv_buf_putn(&b, s->data, s->len);
    long long made = 0;
    long pi = 0;
    while (made < deficit) {
        long next;
        int cp = nv_utf8_decode((const unsigned char *)pad->data, pad->len, pi, &next);
        char tmp[4];
        long n = nv_utf8_encode(cp, tmp);
        nv_buf_putn(&b, tmp, n);
        made++;
        pi = next;
        if (pi >= pad->len) pi = 0;
    }
    if (left) nv_buf_putn(&b, s->data, s->len);
    return nv_val_str(nv_buf_finish(&b));
}

NvVal nv_bi_pad_left(int argc, NvVal *args, const char *chk, int line) {
    return nv_enc_pad("pad_left", argc, args, 1, chk, line);
}
NvVal nv_bi_pad_right(int argc, NvVal *args, const char *chk, int line) {
    return nv_enc_pad("pad_right", argc, args, 0, chk, line);
}

NvVal nv_bi_count(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("count", argc, 2, chk, line);
    NvStr *hay = nv_bi_need_str("count", args[0], chk, line);
    NvStr *needle = nv_bi_need_str("count", args[1], chk, line);
    if (needle->len == 0) {
        nv_errorf(chk, line, "count expects a non-empty needle");
        return nv_nil();
    }
    long long n = 0;
    long pos = 0;
    while (pos + needle->len <= hay->len) {
        long idx = nv_find_bytes(hay->data + pos, hay->len - pos, needle->data, needle->len);
        if (idx < 0) break;
        n++;
        pos += idx + needle->len;
    }
    return nv_int(n);
}

NvVal nv_bi_find_last(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("find_last", argc, 2, chk, line);
    NvStr *hay = nv_bi_need_str("find_last", args[0], chk, line);
    NvStr *needle = nv_bi_need_str("find_last", args[1], chk, line);
    if (needle->len == 0) return nv_int(nv_utf8_count(hay->data, hay->len));
    long best = -1, pos = 0;
    while (pos + needle->len <= hay->len) {
        long idx = nv_find_bytes(hay->data + pos, hay->len - pos, needle->data, needle->len);
        if (idx < 0) break;
        best = pos + idx;
        pos += idx + 1;
    }
    if (best < 0) return nv_int(-1);
    return nv_int(nv_utf8_count(hay->data, best));
}

NvVal nv_enc_char_pred(const char *name, int argc, NvVal *args, int which, const char *chk, int line) {
    nv_bi_arity(name, argc, 1, chk, line);
    NvStr *s = nv_bi_need_str(name, args[0], chk, line);
    if (s->len == 0) return nv_bool(0);
    long i = 0;
    while (i < s->len) {
        long next;
        int cp = nv_utf8_decode((const unsigned char *)s->data, s->len, i, &next);
        int ok = 0;
        switch (which) {
            case 0: ok = nv_cp_is_numeric(cp); break;
            case 1: ok = nv_cp_is_alpha(cp); break;
            case 2: ok = nv_cp_is_alpha(cp) || nv_cp_is_numeric(cp); break;
            case 3: ok = nv_is_ws_cp(cp); break;
            case 4: ok = nv_cp_is_alpha(cp) && nv_cp_is_upper(cp); break;
            case 5: ok = nv_cp_is_alpha(cp) && nv_cp_is_lower(cp); break;
        }
        if (!ok) return nv_bool(0);
        i = next;
    }
    return nv_bool(1);
}

NvVal nv_bi_is_digit(int argc, NvVal *args, const char *chk, int line) {
    return nv_enc_char_pred("is_digit", argc, args, 0, chk, line);
}
NvVal nv_bi_is_alpha(int argc, NvVal *args, const char *chk, int line) {
    return nv_enc_char_pred("is_alpha", argc, args, 1, chk, line);
}
NvVal nv_bi_is_alnum(int argc, NvVal *args, const char *chk, int line) {
    return nv_enc_char_pred("is_alnum", argc, args, 2, chk, line);
}
NvVal nv_bi_is_space(int argc, NvVal *args, const char *chk, int line) {
    return nv_enc_char_pred("is_space", argc, args, 3, chk, line);
}
NvVal nv_bi_is_upper(int argc, NvVal *args, const char *chk, int line) {
    return nv_enc_char_pred("is_upper", argc, args, 4, chk, line);
}
NvVal nv_bi_is_lower(int argc, NvVal *args, const char *chk, int line) {
    return nv_enc_char_pred("is_lower", argc, args, 5, chk, line);
}

NvVal nv_bi_capitalize(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("capitalize", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("capitalize", args[0], chk, line);
    if (s->len == 0) return nv_str_from_cstr("");
    long next;
    int cp = nv_utf8_decode((const unsigned char *)s->data, s->len, 0, &next);
    NvBuf b;
    nv_buf_init(&b);
    char tmp[8];
    long n = nv_cp_upper_full(cp, tmp);
    nv_buf_putn(&b, tmp, n);
    nv_buf_putn(&b, s->data + next, s->len - next);
    return nv_val_str(nv_buf_finish(&b));
}

NvVal nv_bi_truncate(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("truncate", argc, 2, chk, line);
    NvStr *s = nv_bi_need_str("truncate", args[0], chk, line);
    long long max = nv_bi_need_int("truncate", args[1], chk, line);
    if (max < 0) {
        nv_errorf(chk, line, "truncate expects a non-negative max length, got %lld", max);
        return nv_nil();
    }
    long cnt = nv_utf8_count(s->data, s->len);
    if ((long long)cnt <= max) return nv_val_str(nv_str_new(s->data, s->len));
    long cut = nv_utf8_byte_of_char(s->data, s->len, (long)max);
    NvBuf b;
    nv_buf_init(&b);
    nv_buf_putn(&b, s->data, cut);
    nv_buf_puts(&b, "...");
    return nv_val_str(nv_buf_finish(&b));
}

NvVal nv_bi_base64_encode(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("base64_encode", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("base64_encode", args[0], chk, line);
    NvBuf b;
    nv_buf_init(&b);
    long i = 0;
    while (i < s->len) {
        long n = s->len - i;
        if (n > 3) n = 3;
        unsigned b0 = (unsigned char)s->data[i];
        unsigned b1 = n > 1 ? (unsigned char)s->data[i + 1] : 0;
        unsigned b2 = n > 2 ? (unsigned char)s->data[i + 2] : 0;
        unsigned v = (b0 << 16) | (b1 << 8) | b2;
        nv_buf_putc(&b, nv_b64_alpha[(v >> 18) & 63]);
        nv_buf_putc(&b, nv_b64_alpha[(v >> 12) & 63]);
        nv_buf_putc(&b, n > 1 ? nv_b64_alpha[(v >> 6) & 63] : '=');
        nv_buf_putc(&b, n > 2 ? nv_b64_alpha[v & 63] : '=');
        i += n;
    }
    return nv_val_str(nv_buf_finish(&b));
}

int nv_b64_value(unsigned char c) {
    if (c >= 'A' && c <= 'Z') return c - 'A';
    if (c >= 'a' && c <= 'z') return c - 'a' + 26;
    if (c >= '0' && c <= '9') return c - '0' + 52;
    if (c == '+') return 62;
    if (c == '/') return 63;
    return -1;
}

NvVal nv_bi_base64_decode(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("base64_decode", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("base64_decode", args[0], chk, line);
    if (s->len % 4 != 0) {
        nv_errorf(chk, line, "base64_decode: invalid base64 (length must be a multiple of 4)");
        return nv_nil();
    }
    NvBuf out;
    nv_buf_init(&out);
    long total = s->len / 4;
    for (long ci = 0; ci < total; ci++) {
        const unsigned char *c = (const unsigned char *)s->data + ci * 4;
        int last = ci + 1 == total;
        if (c[0] == '=' || c[1] == '=') {
            nv_errorf(chk, line, "base64_decode: invalid base64 (invalid padding)");
            return nv_nil();
        }
        int pad2 = c[2] == '=';
        int pad3 = c[3] == '=';
        if (pad2 && !pad3) {
            nv_errorf(chk, line, "base64_decode: invalid base64 (invalid padding)");
            return nv_nil();
        }
        if ((pad2 || pad3) && !last) {
            nv_errorf(chk, line, "base64_decode: invalid base64 (invalid padding)");
            return nv_nil();
        }
        int v0 = nv_b64_value(c[0]);
        int v1 = nv_b64_value(c[1]);
        int v2, v3;
        if (v0 < 0 || v1 < 0) {
            nv_errorf(chk, line, "base64_decode: invalid base64 (invalid character)");
            return nv_nil();
        }
        v2 = pad2 ? 0 : nv_b64_value(c[2]);
        v3 = pad3 ? 0 : nv_b64_value(c[3]);
        if (v2 < 0 || v3 < 0) {
            nv_errorf(chk, line, "base64_decode: invalid base64 (invalid character)");
            return nv_nil();
        }
        unsigned n = ((unsigned)v0 << 18) | ((unsigned)v1 << 12) | ((unsigned)v2 << 6) | (unsigned)v3;
        nv_buf_putc(&out, (char)(n >> 16));
        if (!pad2) nv_buf_putc(&out, (char)(n >> 8));
        if (!pad3) nv_buf_putc(&out, (char)n);
    }
    if (!nv_utf8_valid(out.data, out.len)) {
        nv_errorf(chk, line, "base64_decode: decoded bytes are not valid UTF-8");
        return nv_nil();
    }
    return nv_val_str(nv_buf_finish(&out));
}

NvVal nv_bi_hex_encode(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("hex_encode", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("hex_encode", args[0], chk, line);
    NvBuf b;
    nv_buf_init(&b);
    for (long i = 0; i < s->len; i++) {
        unsigned char c = (unsigned char)s->data[i];
        nv_buf_putc(&b, nv_hex_lower[c >> 4]);
        nv_buf_putc(&b, nv_hex_lower[c & 0x0F]);
    }
    return nv_val_str(nv_buf_finish(&b));
}

int nv_hex_value(unsigned char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

NvVal nv_bi_hex_decode(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("hex_decode", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("hex_decode", args[0], chk, line);
    if (s->len % 2 != 0) {
        nv_errorf(chk, line, "hex_decode: invalid hex (odd length)");
        return nv_nil();
    }
    NvBuf out;
    nv_buf_init(&out);
    for (long i = 0; i < s->len; i += 2) {
        int hi = nv_hex_value((unsigned char)s->data[i]);
        int lo = nv_hex_value((unsigned char)s->data[i + 1]);
        if (hi < 0 || lo < 0) {
            nv_errorf(chk, line, "hex_decode: invalid hex (invalid digit)");
            return nv_nil();
        }
        nv_buf_putc(&out, (char)((hi << 4) | lo));
    }
    if (!nv_utf8_valid(out.data, out.len)) {
        nv_errorf(chk, line, "hex_decode: decoded bytes are not valid UTF-8");
        return nv_nil();
    }
    return nv_val_str(nv_buf_finish(&out));
}

NvVal nv_bi_url_encode(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("url_encode", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("url_encode", args[0], chk, line);
    NvBuf b;
    nv_buf_init(&b);
    for (long i = 0; i < s->len; i++) {
        unsigned char c = (unsigned char)s->data[i];
        int un = (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') ||
                 c == '-' || c == '_' || c == '.' || c == '~';
        if (un) {
            nv_buf_putc(&b, (char)c);
        } else {
            nv_buf_putc(&b, '%');
            nv_buf_putc(&b, nv_hex_upper[c >> 4]);
            nv_buf_putc(&b, nv_hex_upper[c & 0x0F]);
        }
    }
    return nv_val_str(nv_buf_finish(&b));
}

NvVal nv_bi_url_decode(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("url_decode", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("url_decode", args[0], chk, line);
    NvBuf out;
    nv_buf_init(&out);
    long i = 0;
    while (i < s->len) {
        if (s->data[i] == '%') {
            if (i + 2 >= s->len) {
                nv_errorf(chk, line, "url_decode: invalid percent-encoding");
                return nv_nil();
            }
            int hi = nv_hex_value((unsigned char)s->data[i + 1]);
            int lo = nv_hex_value((unsigned char)s->data[i + 2]);
            if (hi < 0 || lo < 0) {
                nv_errorf(chk, line, "url_decode: invalid percent-encoding");
                return nv_nil();
            }
            nv_buf_putc(&out, (char)((hi << 4) | lo));
            i += 3;
        } else {
            nv_buf_putc(&out, s->data[i]);
            i++;
        }
    }
    if (!nv_utf8_valid(out.data, out.len)) {
        nv_errorf(chk, line, "url_decode: decoded bytes are not valid UTF-8");
        return nv_nil();
    }
    return nv_val_str(nv_buf_finish(&out));
}

/* ---- fmtx builtins (mirror builtins_fmtx.rs) ---- */
long nv_fmtx_char_len(NvStr *s) { return nv_utf8_count(s->data, s->len); }

long nv_fmtx_need_width(const char *name, NvVal v, const char *chk, int line) {
    long long n = nv_bi_need_int(name, v, chk, line);
    if (n < 0) {
        nv_errorf(chk, line, "%s: width must be >= 0", name);
        return 0;
    }
    return (long)n;
}
/* Append exactly count chars taken cyclically from fill. */
void nv_fmtx_push_fill(NvBuf *out, NvStr *fill, long count) {
    if (fill->len == 0) return;
    long pi = 0;
    for (long k = 0; k < count; k++) {
        long next;
        int cp = nv_utf8_decode((const unsigned char *)fill->data, fill->len, pi, &next);
        char tmp[4];
        long n = nv_utf8_encode(cp, tmp);
        nv_buf_putn(out, tmp, n);
        pi = next;
        if (pi >= fill->len) pi = 0;
    }
}

NvVal nv_bi_format(int argc, NvVal *args, const char *chk, int line) {
    if (argc < 1) {
        nv_errorf(chk, line, "format expects at least 1 argument(s)");
        return nv_nil();
    }
    NvStr *t = nv_bi_need_str("format", args[0], chk, line);
    long need = 0;
    long i = 0, ci = 0;
    while (i < t->len) {
        long next;
        int cp = nv_utf8_decode((const unsigned char *)t->data, t->len, i, &next);
        if (cp == '{') {
            if (next >= t->len) {
                nv_errorf(chk, line, "format: unterminated placeholder at end of template");
                return nv_nil();
            }
            long n2;
            int cp2 = nv_utf8_decode((const unsigned char *)t->data, t->len, next, &n2);
            if (cp2 == '{') {
                i = n2;
                ci += 2;
            } else if (cp2 == '}') {
                need++;
                i = n2;
                ci += 2;
            } else {
                nv_errorf(chk, line, "format: invalid placeholder at char %ld (use {} or {{ }})", ci);
                return nv_nil();
            }
        } else if (cp == '}') {
            if (next < t->len) {
                long n2;
                int cp2 = nv_utf8_decode((const unsigned char *)t->data, t->len, next, &n2);
                if (cp2 == '}') {
                    i = n2;
                    ci += 2;
                    continue;
                }
            }
            nv_errorf(chk, line, "format: unmatched '}' at char %ld (use }} for a literal brace)", ci);
            return nv_nil();
        } else {
            i = next;
            ci++;
        }
    }
    if (need != argc - 1) {
        nv_errorf(chk, line, "format: %ld placeholder(s) but %d value(s)", need, argc - 1);
        return nv_nil();
    }
    NvBuf b;
    nv_buf_init(&b);
    int vi = 1;
    i = 0;
    while (i < t->len) {
        long next;
        int cp = nv_utf8_decode((const unsigned char *)t->data, t->len, i, &next);
        if (cp == '{') {
            long n2;
            int cp2 = nv_utf8_decode((const unsigned char *)t->data, t->len, next, &n2);
            if (cp2 == '{') {
                nv_buf_putc(&b, '{');
            } else {
                NvStr *d = nv_display(args[vi]);
                nv_buf_putn(&b, d->data, d->len);
                vi++;
            }
            i = n2;
        } else if (cp == '}') {
            nv_buf_putc(&b, '}');
            i += 2;
        } else {
            nv_buf_putn(&b, t->data + i, next - i);
            i = next;
        }
    }
    return nv_val_str(nv_buf_finish(&b));
}

NvVal nv_bi_pad_center(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("pad_center", argc, 3, chk, line);
    NvStr *s = nv_bi_need_str("pad_center", args[0], chk, line);
    long width = nv_fmtx_need_width("pad_center", args[1], chk, line);
    NvStr *fill = nv_bi_need_str("pad_center", args[2], chk, line);
    if (fill->len == 0) {
        nv_errorf(chk, line, "pad_center: fill must be a non-empty string");
        return nv_nil();
    }
    long len = nv_fmtx_char_len(s);
    if (len >= width) return nv_val_str(nv_str_new(s->data, s->len));
    long total = width - len;
    long left = total / 2;
    long right = total - left;
    NvBuf b;
    nv_buf_init(&b);
    nv_fmtx_push_fill(&b, fill, left);
    nv_buf_putn(&b, s->data, s->len);
    nv_fmtx_push_fill(&b, fill, right);
    return nv_val_str(nv_buf_finish(&b));
}

NvVal nv_bi_commafy(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("commafy", argc, 1, chk, line);
    nv_bi_need_num("commafy", args[0], chk, line);
    NvStr *d = nv_display(args[0]);
    long i = 0;
    int neg = 0;
    if (i < d->len && d->data[i] == '-') { neg = 1; i++; }
    long start = i;
    while (i < d->len && d->data[i] >= '0' && d->data[i] <= '9') i++;
    NvBuf b;
    nv_buf_init(&b);
    if (neg) nv_buf_putc(&b, '-');
    long n = i - start;
    for (long k = 0; k < n; k++) {
        if (k > 0 && (n - k) % 3 == 0) nv_buf_putc(&b, ',');
        nv_buf_putc(&b, d->data[start + k]);
    }
    nv_buf_putn(&b, d->data + i, d->len - i);
    return nv_val_str(nv_buf_finish(&b));
}

NvVal nv_bi_bytes(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("bytes", argc, 1, chk, line);
    double n = nv_bi_need_num("bytes", args[0], chk, line);
    if (!isfinite(n)) {
        nv_errorf(chk, line, "bytes: expects a finite number");
        return nv_nil();
    }
    if (n < 0.0) {
        nv_errorf(chk, line, "bytes: expects a non-negative number");
        return nv_nil();
    }
    const char *units[] = {"B", "KB", "MB", "GB", "TB", "PB", "EB"};
    double v = n;
    int unit = 0;
    while (v >= 1023.95 && unit + 1 < 7) { v /= 1024.0; unit++; }
    NvBuf b;
    nv_buf_init(&b);
    if (unit == 0) {
        NvStr *d = nv_display(args[0]);
        nv_buf_putn(&b, d->data, d->len);
        nv_buf_puts(&b, " B");
    } else {
        char tmp[64];
        snprintf(tmp, sizeof tmp, "%.1f %s", v, units[unit]);
        nv_buf_puts(&b, tmp);
    }
    return nv_val_str(nv_buf_finish(&b));
}

NvVal nv_bi_plural(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("plural", argc, 2, chk, line);
    long long n = nv_bi_need_int("plural", args[0], chk, line);
    NvStr *word = nv_bi_need_str("plural", args[1], chk, line);
    if (word->len == 0) {
        nv_errorf(chk, line, "plural: word must be a non-empty string");
        return nv_nil();
    }
    NvBuf w;
    nv_buf_init(&w);
    if (n == 1 || n == -1) {
        nv_buf_putn(&w, word->data, word->len);
    } else {
        /* lowercase copy for the suffix rules */
        NvBuf low;
        nv_buf_init(&low);
        long i = 0;
        while (i < word->len) {
            long next;
            int cp = nv_utf8_decode((const unsigned char *)word->data, word->len, i, &next);
            char tmp[4];
            long k = nv_cp_lower_full(cp, tmp);
            nv_buf_putn(&low, tmp, k);
            i = next;
        }
        const char *l = low.data;
        long ll = low.len;
        int es = 0;
        if (ll > 0 && (l[ll-1] == 's' || l[ll-1] == 'x' || l[ll-1] == 'z')) es = 1;
        if (ll >= 2 && ((l[ll-2] == 'c' && l[ll-1] == 'h') || (l[ll-2] == 's' && l[ll-1] == 'h'))) es = 1;
        long wchars = nv_utf8_count(word->data, word->len);
        if (!es && ll > 0 && l[ll-1] == 'y' && wchars >= 2) {
            /* previous char of the lowercased string */
            long j = ll - 1;
            while (j > 0 && ((unsigned char)l[j] & 0xC0) == 0x80) j--;
            long pj = j - 1;
            while (pj > 0 && ((unsigned char)l[pj] & 0xC0) == 0x80) pj--;
            int prev = nv_utf8_decode((const unsigned char *)l, ll, pj, &j);
            int vowel = prev == 'a' || prev == 'e' || prev == 'i' || prev == 'o' || prev == 'u';
            if (vowel) {
                nv_buf_putn(&w, word->data, word->len);
                nv_buf_putc(&w, 's');
            } else {
                nv_buf_putn(&w, word->data, word->len - 1);
                nv_buf_puts(&w, "ies");
            }
        } else if (es) {
            nv_buf_putn(&w, word->data, word->len);
            nv_buf_puts(&w, "es");
        } else {
            nv_buf_putn(&w, word->data, word->len);
            nv_buf_putc(&w, 's');
        }
    }
    NvBuf out;
    nv_buf_init(&out);
    char num[32];
    snprintf(num, sizeof num, "%lld", n);
    nv_buf_puts(&out, num);
    nv_buf_putc(&out, ' ');
    nv_buf_putn(&out, w.data, w.len);
    return nv_val_str(nv_buf_finish(&out));
}

NvVal nv_bi_title_case(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("title_case", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("title_case", args[0], chk, line);
    NvBuf b;
    nv_buf_init(&b);
    int start = 1;
    long i = 0;
    while (i < s->len) {
        long next;
        int cp = nv_utf8_decode((const unsigned char *)s->data, s->len, i, &next);
        char tmp[8];
        long n;
        if (nv_is_ws_cp(cp)) {
            nv_buf_putn(&b, s->data + i, next - i);
            start = 1;
        } else if (nv_cp_is_alpha(cp) || nv_cp_is_numeric(cp)) {
            if (start) {
                n = nv_cp_upper_full(cp, tmp);
                start = 0;
            } else {
                n = nv_cp_lower_full(cp, tmp);
            }
            nv_buf_putn(&b, tmp, n);
        } else {
            nv_buf_putn(&b, s->data + i, next - i);
        }
        i = next;
    }
    return nv_val_str(nv_buf_finish(&b));
}

NvVal nv_fmtx_split_words(NvStr *s) {
    NvArr *words = nv_arr_new(4);
    NvBuf cur;
    nv_buf_init(&cur);
    int has_prev = 0;
    int prev = 0;
    long i = 0;
    while (i < s->len) {
        long next;
        int cp = nv_utf8_decode((const unsigned char *)s->data, s->len, i, &next);
        if (!(nv_cp_is_alpha(cp) || nv_cp_is_numeric(cp))) {
            if (cur.len > 0) {
                nv_arr_push(words, nv_val_str(nv_buf_finish(&cur)));
                nv_buf_init(&cur);
            }
            has_prev = 0;
            i = next;
            continue;
        }
        if (has_prev) {
            int next_lower = 0;
            if (next < s->len) {
                long nn;
                int cp2 = nv_utf8_decode((const unsigned char *)s->data, s->len, next, &nn);
                next_lower = nv_cp_is_lower(cp2);
            }
            if (nv_cp_is_upper(cp) && (!nv_cp_is_upper(prev) || next_lower) && cur.len > 0) {
                nv_arr_push(words, nv_val_str(nv_buf_finish(&cur)));
                nv_buf_init(&cur);
            }
        }
        {
            char tmp[8];
            long n = nv_cp_lower_full(cp, tmp);
            nv_buf_putn(&cur, tmp, n);
        }
        prev = cp;
        has_prev = 1;
        i = next;
    }
    if (cur.len > 0) nv_arr_push(words, nv_val_str(nv_buf_finish(&cur)));
    return nv_val_arr(words);
}

NvVal nv_fmtx_case_join(NvStr *s, int mode) {
    NvArr *words = nv_fmtx_split_words(s).u.a;
    NvBuf b;
    nv_buf_init(&b);
    for (long k = 0; k < words->len; k++) {
        NvStr *w = words->items[k].u.s;
        if (k > 0) {
            if (mode == 0) nv_buf_putc(&b, '_');
            else if (mode == 2) nv_buf_putc(&b, '-');
        }
        if (mode == 1 && k > 0) {
            long next;
            int cp = nv_utf8_decode((const unsigned char *)w->data, w->len, 0, &next);
            char tmp[8];
            long n = nv_cp_upper_full(cp, tmp);
            nv_buf_putn(&b, tmp, n);
            nv_buf_putn(&b, w->data + next, w->len - next);
        } else {
            nv_buf_putn(&b, w->data, w->len);
        }
    }
    return nv_val_str(nv_buf_finish(&b));
}

NvVal nv_bi_snake_case(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("snake_case", argc, 1, chk, line);
    return nv_fmtx_case_join(nv_bi_need_str("snake_case", args[0], chk, line), 0);
}
NvVal nv_bi_camel_case(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("camel_case", argc, 1, chk, line);
    return nv_fmtx_case_join(nv_bi_need_str("camel_case", args[0], chk, line), 1);
}
NvVal nv_bi_kebab_case(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("kebab_case", argc, 1, chk, line);
    return nv_fmtx_case_join(nv_bi_need_str("kebab_case", args[0], chk, line), 2);
}

NvVal nv_bi_wrap(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("wrap", argc, 2, chk, line);
    NvStr *s = nv_bi_need_str("wrap", args[0], chk, line);
    long long width = nv_bi_need_int("wrap", args[1], chk, line);
    if (width < 1) {
        nv_errorf(chk, line, "wrap: width must be >= 1");
        return nv_nil();
    }
    NvBuf out;
    nv_buf_init(&out);
    int first_line = 1;
    long pos = 0;
    for (;;) {
        long nl = pos;
        while (nl < s->len && s->data[nl] != '\n') nl++;
        /* words of the line: runs of non-whitespace */
        NvBuf cur;
        nv_buf_init(&cur);
        long cur_len = 0;
        int cur_empty = 1;
        long i = pos;
        while (i < nl) {
            long next;
            int cp = nv_utf8_decode((const unsigned char *)s->data, nl, i, &next);
            if (nv_is_ws_cp(cp)) { i = next; continue; }
            long wstart = i;
            while (i < nl) {
                long n2;
                int cp2 = nv_utf8_decode((const unsigned char *)s->data, nl, i, &n2);
                if (nv_is_ws_cp(cp2)) break;
                i = n2;
            }
            long wlen = nv_utf8_count(s->data + wstart, i - wstart);
            if (cur_empty) {
                nv_buf_putn(&cur, s->data + wstart, i - wstart);
                cur_len = wlen;
                cur_empty = 0;
            } else if (cur_len + 1 + wlen <= width) {
                nv_buf_putc(&cur, ' ');
                nv_buf_putn(&cur, s->data + wstart, i - wstart);
                cur_len += 1 + wlen;
            } else {
                if (!first_line) nv_buf_putc(&out, '\n');
                nv_buf_putn(&out, cur.data, cur.len);
                first_line = 0;
                nv_buf_init(&cur);
                nv_buf_putn(&cur, s->data + wstart, i - wstart);
                cur_len = wlen;
            }
        }
        if (!cur_empty) {
            if (!first_line) nv_buf_putc(&out, '\n');
            nv_buf_putn(&out, cur.data, cur.len);
            first_line = 0;
        } else {
            if (!first_line) nv_buf_putc(&out, '\n');
            first_line = 0;
        }
        if (nl >= s->len) break;
        pos = nl + 1;
    }
    return nv_val_str(nv_buf_finish(&out));
}

NvVal nv_bi_indent(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("indent", argc, 2, chk, line);
    NvStr *s = nv_bi_need_str("indent", args[0], chk, line);
    long long nn = nv_bi_need_int("indent", args[1], chk, line);
    if (nn < 0) {
        nv_errorf(chk, line, "indent: count must be >= 0");
        return nv_nil();
    }
    if (nn == 0) return nv_val_str(nv_str_new(s->data, s->len));
    NvBuf out;
    nv_buf_init(&out);
    long pos = 0;
    int first = 1;
    for (;;) {
        long nl = pos;
        while (nl < s->len && s->data[nl] != '\n') nl++;
        if (!first) nv_buf_putc(&out, '\n');
        first = 0;
        if (nl > pos) {
            for (long k = 0; k < nn; k++) nv_buf_putc(&out, ' ');
        }
        nv_buf_putn(&out, s->data + pos, nl - pos);
        if (nl >= s->len) break;
        pos = nl + 1;
    }
    return nv_val_str(nv_buf_finish(&out));
}

NvVal nv_bi_center_block(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("center_block", argc, 2, chk, line);
    NvStr *s = nv_bi_need_str("center_block", args[0], chk, line);
    long width = nv_fmtx_need_width("center_block", args[1], chk, line);
    NvBuf out;
    nv_buf_init(&out);
    long pos = 0;
    int first = 1;
    for (;;) {
        long nl = pos;
        while (nl < s->len && s->data[nl] != '\n') nl++;
        if (!first) nv_buf_putc(&out, '\n');
        first = 0;
        if (nl > pos) {
            long len = nv_utf8_count(s->data + pos, nl - pos);
            if (len < width) {
                for (long k = 0; k < (width - len) / 2; k++) nv_buf_putc(&out, ' ');
            }
            nv_buf_putn(&out, s->data + pos, nl - pos);
        }
        if (nl >= s->len) break;
        pos = nl + 1;
    }
    return nv_val_str(nv_buf_finish(&out));
}

/* ---- json builtins (mirror builtins_json.rs) ---- */
#define NV_JSON_MAX_DEPTH 500
typedef struct {
    const char *src;
    long len;
    long pos;
    int err;
    long errpos;
    char errmsg[96];
} NvJsonP;

void nv_json_perr(NvJsonP *p, const char *reason, long at) {
    if (p->err) return;
    p->err = 1;
    p->errpos = at;
    snprintf(p->errmsg, sizeof p->errmsg, "%s", reason);
}
void nv_json_perr_char(NvJsonP *p, int ch, long at) {
    char tmp[32];
    long n = 0;
    if (ch == '\'') { tmp[n++]='\''; tmp[n++]='\\'; tmp[n++]='\''; }
    else if (ch == '\\') { tmp[n++]='\''; tmp[n++]='\\'; tmp[n++]='\\'; tmp[n++]='\''; }
    else if (ch == '\n') { tmp[n++]='\''; tmp[n++]='\\'; tmp[n++]='n'; tmp[n++]='\''; }
    else if (ch == '\r') { tmp[n++]='\''; tmp[n++]='\\'; tmp[n++]='r'; tmp[n++]='\''; }
    else if (ch == '\t') { tmp[n++]='\''; tmp[n++]='\\'; tmp[n++]='t'; tmp[n++]='\''; }
    else if (ch < 0x20 || ch == 0x7F) { n += snprintf(tmp + n, sizeof tmp - (size_t)n, "'\\u{%x}'", ch); }
    else {
        tmp[n++] = '\'';
        n += nv_utf8_encode(ch, tmp + n);
        tmp[n++] = '\'';
    }
    tmp[n] = '\0';
    if (p->err) return;
    p->err = 1;
    p->errpos = at;
    snprintf(p->errmsg, sizeof p->errmsg, "unexpected character %s", tmp);
}
void nv_json_skip_ws(NvJsonP *p) {
    while (p->pos < p->len) {
        char c = p->src[p->pos];
        if (c == ' ' || c == '\t' || c == '\n' || c == '\r') p->pos++;
        else break;
    }
}
NvVal nv_json_parse_value(NvJsonP *p, long depth);
NvVal nv_json_parse_object(NvJsonP *p, long depth);
NvVal nv_json_parse_array(NvJsonP *p, long depth);
NvVal nv_json_parse_string(NvJsonP *p);
NvVal nv_json_parse_number(NvJsonP *p);
int nv_json_read_hex4(NvJsonP *p, unsigned *out) {
    long start = p->pos;
    if (start + 4 > p->len) {
        nv_json_perr(p, "incomplete \\u escape", start);
        return 0;
    }
    unsigned val = 0;
    for (int i = 0; i < 4; i++) {
        unsigned char b = (unsigned char)p->src[start + i];
        unsigned d;
        if (b >= '0' && b <= '9') d = b - '0';
        else if (b >= 'a' && b <= 'f') d = b - 'a' + 10;
        else if (b >= 'A' && b <= 'F') d = b - 'A' + 10;
        else {
            nv_json_perr(p, "invalid \\u escape", start);
            return 0;
        }
        val = (val << 4) | d;
    }
    p->pos = start + 4;
    *out = val;
    return 1;
}
NvVal nv_json_parse_string(NvJsonP *p) {
    p->pos++; /* opening quote */
    NvBuf out;
    nv_buf_init(&out);
    for (;;) {
        if (p->pos >= p->len) {
            nv_json_perr(p, "unterminated string", p->pos);
            return nv_nil();
        }
        unsigned char b = (unsigned char)p->src[p->pos];
        if (b == '"') {
            p->pos++;
            return nv_val_str(nv_buf_finish(&out));
        } else if (b == '\\') {
            long esc_pos = p->pos;
            p->pos++;
            if (p->pos >= p->len) {
                nv_json_perr(p, "unterminated string", p->pos);
                return nv_nil();
            }
            char e = p->src[p->pos];
            p->pos++;
            switch (e) {
                case '"': nv_buf_putc(&out, '"'); break;
                case '\\': nv_buf_putc(&out, '\\'); break;
                case '/': nv_buf_putc(&out, '/'); break;
                case 'b': nv_buf_putc(&out, '\b'); break;
                case 'f': nv_buf_putc(&out, '\f'); break;
                case 'n': nv_buf_putc(&out, '\n'); break;
                case 'r': nv_buf_putc(&out, '\r'); break;
                case 't': nv_buf_putc(&out, '\t'); break;
                case 'u': {
                    unsigned cu;
                    if (!nv_json_read_hex4(p, &cu)) return nv_nil();
                    unsigned cp;
                    if (cu >= 0xD800 && cu <= 0xDBFF) {
                        if (p->pos + 6 > p->len || p->src[p->pos] != '\\' || p->src[p->pos + 1] != 'u') {
                            nv_json_perr(p, "unpaired high surrogate in \\u escape", esc_pos);
                            return nv_nil();
                        }
                        p->pos += 2;
                        unsigned lo;
                        if (!nv_json_read_hex4(p, &lo)) return nv_nil();
                        if (!(lo >= 0xDC00 && lo <= 0xDFFF)) {
                            nv_json_perr(p, "invalid low surrogate in \\u escape", esc_pos);
                            return nv_nil();
                        }
                        cp = 0x10000 + ((cu - 0xD800) << 10) + (lo - 0xDC00);
                    } else if (cu >= 0xDC00 && cu <= 0xDFFF) {
                        nv_json_perr(p, "unpaired low surrogate in \\u escape", esc_pos);
                        return nv_nil();
                    } else {
                        cp = cu;
                    }
                    if (cp > 0x10FFFF) {
                        nv_json_perr(p, "invalid unicode escape", esc_pos);
                        return nv_nil();
                    }
                    char tmp[4];
                    long n = nv_utf8_encode((int)cp, tmp);
                    nv_buf_putn(&out, tmp, n);
                    break;
                }
                default:
                    nv_json_perr(p, "invalid escape sequence", esc_pos);
                    return nv_nil();
            }
        } else if (b <= 0x1F) {
            nv_json_perr(p, "unescaped control character in string", p->pos);
            return nv_nil();
        } else {
            long next;
            nv_utf8_decode((const unsigned char *)p->src, p->len, p->pos, &next);
            nv_buf_putn(&out, p->src + p->pos, next - p->pos);
            p->pos = next;
        }
    }
}
NvVal nv_json_parse_number(NvJsonP *p) {
    long start = p->pos;
    const char *b = p->src;
    long n = p->len;
    long i = p->pos;
    if (i < n && b[i] == '-') i++;
    if (i >= n || !(b[i] >= '0' && b[i] <= '9')) {
        nv_json_perr(p, "invalid number", start);
        return nv_nil();
    }
    if (b[i] == '0') {
        i++;
        if (i < n && b[i] >= '0' && b[i] <= '9') {
            nv_json_perr(p, "invalid number (leading zero)", start);
            return nv_nil();
        }
    } else {
        while (i < n && b[i] >= '0' && b[i] <= '9') i++;
    }
    int is_plain_int = 1;
    if (i < n && b[i] == '.') {
        is_plain_int = 0;
        i++;
        if (i >= n || !(b[i] >= '0' && b[i] <= '9')) {
            nv_json_perr(p, "invalid number (missing digits after decimal point)", start);
            return nv_nil();
        }
        while (i < n && b[i] >= '0' && b[i] <= '9') i++;
    }
    if (i < n && (b[i] == 'e' || b[i] == 'E')) {
        is_plain_int = 0;
        i++;
        if (i < n && (b[i] == '+' || b[i] == '-')) i++;
        if (i >= n || !(b[i] >= '0' && b[i] <= '9')) {
            nv_json_perr(p, "invalid number (missing exponent digits)", start);
            return nv_nil();
        }
        while (i < n && b[i] >= '0' && b[i] <= '9') i++;
    }
    long textlen = i - start;
    char *tmp = (char *)nv_alloc((size_t)textlen + 1);
    memcpy(tmp, b + start, (size_t)textlen);
    tmp[textlen] = '\0';
    p->pos = i;
    NvVal res = nv_nil();
    int done = 0;
    if (is_plain_int) {
        long long iv;
        if (nv_parse_i64(tmp, textlen, &iv)) {
            res = nv_int(iv);
            done = 1;
        }
    }
    if (!done) {
        double f = strtod(tmp, NULL);
        if (!isfinite(f)) {
            nv_json_perr(p, "number out of range", start);
        } else if (!is_plain_int && f == trunc(f) && f >= -9223372036854775808.0 &&
                   f < 9223372036854775808.0) {
            res = nv_int((long long)f);
        } else {
            res = nv_float(f);
        }
    }
    free(tmp);
    return res;
}
NvVal nv_json_parse_literal(NvJsonP *p, const char *lit, NvVal val) {
    long start = p->pos;
    long end = start + (long)strlen(lit);
    if (end <= p->len && memcmp(p->src + start, lit, (size_t)(end - start)) == 0) {
        p->pos = end;
        return val;
    }
    char reason[64];
    snprintf(reason, sizeof reason, "invalid literal (expected %s)", lit);
    nv_json_perr(p, reason, start);
    return nv_nil();
}
NvVal nv_json_parse_object(NvJsonP *p, long depth) {
    if (depth >= NV_JSON_MAX_DEPTH) {
        nv_json_perr(p, "maximum nesting depth exceeded", p->pos);
        return nv_nil();
    }
    p->pos++; /* '{' */
    NvMap *m = nv_map_alloc();
    nv_json_skip_ws(p);
    if (p->pos < p->len && p->src[p->pos] == '}') {
        p->pos++;
        return nv_val_map(m);
    }
    for (;;) {
        nv_json_skip_ws(p);
        if (p->pos >= p->len) { nv_json_perr(p, "unterminated object", p->pos); return nv_nil(); }
        if (p->src[p->pos] != '"') { nv_json_perr(p, "expected string key in object", p->pos); return nv_nil(); }
        NvVal key = nv_json_parse_string(p);
        if (p->err) return nv_nil();
        nv_json_skip_ws(p);
        if (!(p->pos < p->len && p->src[p->pos] == ':')) {
            nv_json_perr(p, "expected ':' after object key", p->pos);
            return nv_nil();
        }
        p->pos++;
        nv_json_skip_ws(p);
        if (p->pos >= p->len) { nv_json_perr(p, "unexpected end of input", p->pos); return nv_nil(); }
        NvVal val = nv_json_parse_value(p, depth + 1);
        if (p->err) return nv_nil();
        nv_map_set(m, key, val);
        nv_json_skip_ws(p);
        if (p->pos < p->len && p->src[p->pos] == ',') {
            p->pos++;
        } else if (p->pos < p->len && p->src[p->pos] == '}') {
            p->pos++;
            break;
        } else if (p->pos < p->len) {
            nv_json_perr(p, "expected ',' or '}' in object", p->pos);
            return nv_nil();
        } else {
            nv_json_perr(p, "unterminated object", p->pos);
            return nv_nil();
        }
    }
    return nv_val_map(m);
}
NvVal nv_json_parse_array(NvJsonP *p, long depth) {
    if (depth >= NV_JSON_MAX_DEPTH) {
        nv_json_perr(p, "maximum nesting depth exceeded", p->pos);
        return nv_nil();
    }
    p->pos++; /* '[' */
    NvArr *a = nv_arr_new(4);
    nv_json_skip_ws(p);
    if (p->pos < p->len && p->src[p->pos] == ']') {
        p->pos++;
        return nv_val_arr(a);
    }
    for (;;) {
        nv_json_skip_ws(p);
        if (p->pos >= p->len) { nv_json_perr(p, "unexpected end of input", p->pos); return nv_nil(); }
        NvVal v = nv_json_parse_value(p, depth + 1);
        if (p->err) return nv_nil();
        nv_arr_push(a, v);
        nv_json_skip_ws(p);
        if (p->pos < p->len && p->src[p->pos] == ',') {
            p->pos++;
        } else if (p->pos < p->len && p->src[p->pos] == ']') {
            p->pos++;
            break;
        } else if (p->pos < p->len) {
            nv_json_perr(p, "expected ',' or ']' in array", p->pos);
            return nv_nil();
        } else {
            nv_json_perr(p, "unterminated array", p->pos);
            return nv_nil();
        }
    }
    return nv_val_arr(a);
}
NvVal nv_json_parse_value(NvJsonP *p, long depth) {
    if (p->pos >= p->len) {
        nv_json_perr(p, "unexpected end of input", p->pos);
        return nv_nil();
    }
    char b = p->src[p->pos];
    if (b == '{') return nv_json_parse_object(p, depth);
    if (b == '[') return nv_json_parse_array(p, depth);
    if (b == '"') return nv_json_parse_string(p);
    if (b == 't') return nv_json_parse_literal(p, "true", nv_bool(1));
    if (b == 'f') return nv_json_parse_literal(p, "false", nv_bool(0));
    if (b == 'n') return nv_json_parse_literal(p, "null", nv_nil());
    if (b == '-' || (b >= '0' && b <= '9')) return nv_json_parse_number(p);
    {
        long next;
        int ch = nv_utf8_decode((const unsigned char *)p->src, p->len, p->pos, &next);
        nv_json_perr_char(p, ch, p->pos);
        return nv_nil();
    }
}
int nv_json_parse_doc(NvJsonP *p, NvVal *out) {
    nv_json_skip_ws(p);
    if (p->pos >= p->len) {
        nv_json_perr(p, "unexpected end of input", p->pos);
        return 0;
    }
    NvVal v = nv_json_parse_value(p, 0);
    if (p->err) return 0;
    nv_json_skip_ws(p);
    if (p->pos < p->len) {
        nv_json_perr(p, "trailing characters after value", p->pos);
        return 0;
    }
    *out = v;
    return 1;
}
void nv_json_push_string(NvBuf *out, const char *s, long len) {
    nv_buf_putc(out, '"');
    long i = 0;
    while (i < len) {
        long next;
        int c = nv_utf8_decode((const unsigned char *)s, len, i, &next);
        switch (c) {
            case '"': nv_buf_puts(out, "\\\""); break;
            case '\\': nv_buf_puts(out, "\\\\"); break;
            case '\n': nv_buf_puts(out, "\\n"); break;
            case '\r': nv_buf_puts(out, "\\r"); break;
            case '\t': nv_buf_puts(out, "\\t"); break;
            case '\b': nv_buf_puts(out, "\\b"); break;
            case '\f': nv_buf_puts(out, "\\f"); break;
            default:
                if (c < 0x20) {
                    char tmp[8];
                    snprintf(tmp, sizeof tmp, "\\u%04x", (unsigned)c);
                    nv_buf_puts(out, tmp);
                } else {
                    nv_buf_putn(out, s + i, next - i);
                }
        }
        i = next;
    }
    nv_buf_putc(out, '"');
}
void nv_json_indent(NvBuf *out, long level) {
    for (long k = 0; k < level * 2; k++) nv_buf_putc(out, ' ');
}
void nv_json_write(const char *name, NvVal v, int pretty, long depth, NvBuf *out, const char *chk, int line) {
    if (nv_exc) return;
    if (depth > NV_JSON_MAX_DEPTH) {
        nv_errorf(chk, line, "%s: maximum nesting depth exceeded or circular reference", name);
        return;
    }
    switch (v.tag) {
        case NV_NIL:
            nv_buf_puts(out, "null");
            return;
        case NV_BOOL:
            nv_buf_puts(out, v.u.b ? "true" : "false");
            return;
        case NV_INT: {
            char tmp[32];
            snprintf(tmp, sizeof tmp, "%lld", v.u.i);
            nv_buf_puts(out, tmp);
            return;
        }
        case NV_FLOAT: {
            if (!isfinite(v.u.f)) {
                nv_errorf(chk, line, "%s: non-finite number", name);
                return;
            }
            NvBuf fb;
            nv_buf_init(&fb);
            nv_buf_float(&fb, v.u.f);
            int has = 0;
            for (long k = 0; k < fb.len; k++)
                if (fb.data[k] == '.' || fb.data[k] == 'e' || fb.data[k] == 'E') has = 1;
            nv_buf_putn(out, fb.data, fb.len);
            if (!has) nv_buf_puts(out, ".0");
            return;
        }
        case NV_STR:
            nv_json_push_string(out, v.u.s->data, v.u.s->len);
            return;
        case NV_ARR: {
            NvArr *a = v.u.a;
            if (a->len == 0) { nv_buf_puts(out, "[]"); return; }
            nv_buf_putc(out, '[');
            for (long k = 0; k < a->len; k++) {
                if (k > 0) nv_buf_putc(out, ',');
                if (pretty) { nv_buf_putc(out, '\n'); nv_json_indent(out, depth + 1); }
                nv_json_write(name, a->items[k], pretty, depth + 1, out, chk, line);
                if (nv_exc) return;
            }
            if (pretty) { nv_buf_putc(out, '\n'); nv_json_indent(out, depth); }
            nv_buf_putc(out, ']');
            return;
        }
        case NV_MAP: {
            NvMap *m = v.u.m;
            for (long k = 0; k < m->len; k++) {
                if (m->keys[k].tag != NV_STR) {
                    nv_errorf(chk, line, "%s: object key must be a string, got %s", name, nv_type_name(m->keys[k]));
                    return;
                }
            }
            if (m->len == 0) { nv_buf_puts(out, "{}"); return; }
            nv_buf_putc(out, '{');
            for (long k = 0; k < m->len; k++) {
                if (k > 0) nv_buf_putc(out, ',');
                if (pretty) { nv_buf_putc(out, '\n'); nv_json_indent(out, depth + 1); }
                NvStr *ks = m->keys[k].u.s;
                nv_json_push_string(out, ks->data, ks->len);
                nv_buf_putc(out, ':');
                if (pretty) nv_buf_putc(out, ' ');
                nv_json_write(name, m->vals[k], pretty, depth + 1, out, chk, line);
                if (nv_exc) return;
            }
            if (pretty) { nv_buf_putc(out, '\n'); nv_json_indent(out, depth); }
            nv_buf_putc(out, '}');
            return;
        }
        default:
            nv_errorf(chk, line, "%s: cannot serialize %s", name, nv_type_name(v));
            return;
    }
}

NvVal nv_bi_json_parse(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("json_parse", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("json_parse", args[0], chk, line);
    NvJsonP p;
    p.src = s->data;
    p.len = s->len;
    p.pos = 0;
    p.err = 0;
    p.errpos = 0;
    p.errmsg[0] = '\0';
    NvVal out = nv_nil();
    if (!nv_json_parse_doc(&p, &out)) {
        nv_errorf(chk, line, "json_parse: %s at byte %ld", p.errmsg, p.errpos);
        return nv_nil();
    }
    return out;
}
NvVal nv_bi_json_stringify(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("json_stringify", argc, 1, chk, line);
    NvBuf out;
    nv_buf_init(&out);
    nv_json_write("json_stringify", args[0], 0, 0, &out, chk, line);
    if (nv_exc) return nv_nil();
    return nv_val_str(nv_buf_finish(&out));
}
NvVal nv_bi_json_pretty(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("json_pretty", argc, 1, chk, line);
    NvBuf out;
    nv_buf_init(&out);
    nv_json_write("json_pretty", args[0], 1, 0, &out, chk, line);
    if (nv_exc) return nv_nil();
    return nv_val_str(nv_buf_finish(&out));
}
NvVal nv_bi_json_valid(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("json_valid", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("json_valid", args[0], chk, line);
    NvJsonP p;
    p.src = s->data;
    p.len = s->len;
    p.pos = 0;
    p.err = 0;
    p.errpos = 0;
    p.errmsg[0] = '\0';
    NvVal out = nv_nil();
    return nv_bool(nv_json_parse_doc(&p, &out));
}

/* ---- crypto builtins (mirror builtins_crypto.rs) ---- */
void nv_crypto_hex(const unsigned char *bytes, long n, NvBuf *out) {
    for (long i = 0; i < n; i++) {
        nv_buf_putc(out, nv_hex_lower[bytes[i] >> 4]);
        nv_buf_putc(out, nv_hex_lower[bytes[i] & 0x0F]);
    }
}
const unsigned nv_k256[64] = {
    0x428a2f98u, 0x71374491u, 0xb5c0fbcfu, 0xe9b5dba5u, 0x3956c25bu, 0x59f111f1u, 0x923f82a4u, 0xab1c5ed5u,
    0xd807aa98u, 0x12835b01u, 0x243185beu, 0x550c7dc3u, 0x72be5d74u, 0x80deb1feu, 0x9bdc06a7u, 0xc19bf174u,
    0xe49b69c1u, 0xefbe4786u, 0x0fc19dc6u, 0x240ca1ccu, 0x2de92c6fu, 0x4a7484aau, 0x5cb0a9dcu, 0x76f988dau,
    0x983e5152u, 0xa831c66du, 0xb00327c8u, 0xbf597fc7u, 0xc6e00bf3u, 0xd5a79147u, 0x06ca6351u, 0x14292967u,
    0x27b70a85u, 0x2e1b2138u, 0x4d2c6dfcu, 0x53380d13u, 0x650a7354u, 0x766a0abbu, 0x81c2c92eu, 0x92722c85u,
    0xa2bfe8a1u, 0xa81a664bu, 0xc24b8b70u, 0xc76c51a3u, 0xd192e819u, 0xd6990624u, 0xf40e3585u, 0x106aa070u,
    0x19a4c116u, 0x1e376c08u, 0x2748774cu, 0x34b0bcb5u, 0x391c0cb3u, 0x4ed8aa4au, 0x5b9cca4fu, 0x682e6ff3u,
    0x748f82eeu, 0x78a5636fu, 0x84c87814u, 0x8cc70208u, 0x90befffau, 0xa4506cebu, 0xbef9a3f7u, 0xc67178f2u,
};
unsigned nv_rotr32(unsigned x, int n) { return (x >> n) | (x << (32 - n)); }
unsigned nv_rotl32(unsigned x, int n) { return (x << n) | (x >> (32 - n)); }
void nv_sha256_bytes(const unsigned char *data, long len, unsigned char out[32]) {
    unsigned h[8] = {0x6a09e667u, 0xbb67ae85u, 0x3c6ef372u, 0xa54ff53au,
                     0x510e527fu, 0x9b05688cu, 0x1f83d9abu, 0x5be0cd19u};
    unsigned long long bit_len = (unsigned long long)len * 8ULL;
    long total = len + 1;
    while (total % 64 != 56) total++;
    total += 8;
    unsigned char *msg = (unsigned char *)nv_alloc((size_t)total);
    memcpy(msg, data, (size_t)len);
    msg[len] = 0x80;
    for (long k = len + 1; k < total - 8; k++) msg[k] = 0;
    for (int k = 0; k < 8; k++) msg[total - 1 - k] = (unsigned char)(bit_len >> (8 * k));
    for (long off = 0; off < total; off += 64) {
        unsigned w[64];
        for (int i = 0; i < 16; i++) {
            const unsigned char *c = msg + off + 4 * i;
            w[i] = ((unsigned)c[0] << 24) | ((unsigned)c[1] << 16) | ((unsigned)c[2] << 8) | (unsigned)c[3];
        }
        for (int i = 16; i < 64; i++) {
            unsigned s0 = nv_rotr32(w[i - 15], 7) ^ nv_rotr32(w[i - 15], 18) ^ (w[i - 15] >> 3);
            unsigned s1 = nv_rotr32(w[i - 2], 17) ^ nv_rotr32(w[i - 2], 19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16] + s0 + w[i - 7] + s1;
        }
        unsigned a = h[0], b = h[1], c = h[2], d = h[3], e = h[4], f = h[5], g = h[6], hh = h[7];
        for (int i = 0; i < 64; i++) {
            unsigned s1 = nv_rotr32(e, 6) ^ nv_rotr32(e, 11) ^ nv_rotr32(e, 25);
            unsigned ch = (e & f) ^ ((~e) & g);
            unsigned temp1 = hh + s1 + ch + nv_k256[i] + w[i];
            unsigned s0 = nv_rotr32(a, 2) ^ nv_rotr32(a, 13) ^ nv_rotr32(a, 22);
            unsigned maj = (a & b) ^ (a & c) ^ (b & c);
            unsigned temp2 = s0 + maj;
            hh = g; g = f; f = e; e = d + temp1; d = c; c = b; b = a; a = temp1 + temp2;
        }
        h[0] += a; h[1] += b; h[2] += c; h[3] += d; h[4] += e; h[5] += f; h[6] += g; h[7] += hh;
    }
    free(msg);
    for (int i = 0; i < 8; i++) {
        out[4 * i] = (unsigned char)(h[i] >> 24);
        out[4 * i + 1] = (unsigned char)(h[i] >> 16);
        out[4 * i + 2] = (unsigned char)(h[i] >> 8);
        out[4 * i + 3] = (unsigned char)h[i];
    }
}
void nv_sha1_bytes(const unsigned char *data, long len, unsigned char out[20]) {
    unsigned h[5] = {0x67452301u, 0xefcdab89u, 0x98badcfeu, 0x10325476u, 0xc3d2e1f0u};
    unsigned long long bit_len = (unsigned long long)len * 8ULL;
    long total = len + 1;
    while (total % 64 != 56) total++;
    total += 8;
    unsigned char *msg = (unsigned char *)nv_alloc((size_t)total);
    memcpy(msg, data, (size_t)len);
    msg[len] = 0x80;
    for (long k = len + 1; k < total - 8; k++) msg[k] = 0;
    for (int k = 0; k < 8; k++) msg[total - 1 - k] = (unsigned char)(bit_len >> (8 * k));
    for (long off = 0; off < total; off += 64) {
        unsigned w[80];
        for (int i = 0; i < 16; i++) {
            const unsigned char *c = msg + off + 4 * i;
            w[i] = ((unsigned)c[0] << 24) | ((unsigned)c[1] << 16) | ((unsigned)c[2] << 8) | (unsigned)c[3];
        }
        for (int i = 16; i < 80; i++) w[i] = nv_rotl32(w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16], 1);
        unsigned a = h[0], b = h[1], c = h[2], d = h[3], e = h[4];
        for (int i = 0; i < 80; i++) {
            unsigned f, k;
            if (i <= 19) { f = (b & c) | ((~b) & d); k = 0x5a827999u; }
            else if (i <= 39) { f = b ^ c ^ d; k = 0x6ed9eba1u; }
            else if (i <= 59) { f = (b & c) | (b & d) | (c & d); k = 0x8f1bbcdcu; }
            else { f = b ^ c ^ d; k = 0xca62c1d6u; }
            unsigned temp = nv_rotl32(a, 5) + f + e + k + w[i];
            e = d; d = c; c = nv_rotl32(b, 30); b = a; a = temp;
        }
        h[0] += a; h[1] += b; h[2] += c; h[3] += d; h[4] += e;
    }
    free(msg);
    for (int i = 0; i < 5; i++) {
        out[4 * i] = (unsigned char)(h[i] >> 24);
        out[4 * i + 1] = (unsigned char)(h[i] >> 16);
        out[4 * i + 2] = (unsigned char)(h[i] >> 8);
        out[4 * i + 3] = (unsigned char)h[i];
    }
}
const unsigned nv_md5_s[64] = {
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
    5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
    4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
    6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
};
const unsigned nv_md5_k[64] = {
    0xd76aa478u, 0xe8c7b756u, 0x242070dbu, 0xc1bdceeeu, 0xf57c0fafu, 0x4787c62au, 0xa8304613u, 0xfd469501u,
    0x698098d8u, 0x8b44f7afu, 0xffff5bb1u, 0x895cd7beu, 0x6b901122u, 0xfd987193u, 0xa679438eu, 0x49b40821u,
    0xf61e2562u, 0xc040b340u, 0x265e5a51u, 0xe9b6c7aau, 0xd62f105du, 0x02441453u, 0xd8a1e681u, 0xe7d3fbc8u,
    0x21e1cde6u, 0xc33707d6u, 0xf4d50d87u, 0x455a14edu, 0xa9e3e905u, 0xfcefa3f8u, 0x676f02d9u, 0x8d2a4c8au,
    0xfffa3942u, 0x8771f681u, 0x6d9d6122u, 0xfde5380cu, 0xa4beea44u, 0x4bdecfa9u, 0xf6bb4b60u, 0xbebfbc70u,
    0x289b7ec6u, 0xeaa127fau, 0xd4ef3085u, 0x04881d05u, 0xd9d4d039u, 0xe6db99e5u, 0x1fa27cf8u, 0xc4ac5665u,
    0xf4292244u, 0x432aff97u, 0xab9423a7u, 0xfc93a039u, 0x655b59c3u, 0x8f0ccc92u, 0xffeff47du, 0x85845dd1u,
    0x6fa87e4fu, 0xfe2ce6e0u, 0xa3014314u, 0x4e0811a1u, 0xf7537e82u, 0xbd3af235u, 0x2ad7d2bbu, 0xeb86d391u,
};
void nv_md5_bytes(const unsigned char *data, long len, unsigned char out[16]) {
    unsigned a0 = 0x67452301u, b0 = 0xefcdab89u, c0 = 0x98badcfeu, d0 = 0x10325476u;
    unsigned long long bit_len = (unsigned long long)len * 8ULL;
    long total = len + 1;
    while (total % 64 != 56) total++;
    total += 8;
    unsigned char *msg = (unsigned char *)nv_alloc((size_t)total);
    memcpy(msg, data, (size_t)len);
    msg[len] = 0x80;
    for (long k = len + 1; k < total - 8; k++) msg[k] = 0;
    for (int k = 0; k < 8; k++) msg[total - 8 + k] = (unsigned char)(bit_len >> (8 * k));
    for (long off = 0; off < total; off += 64) {
        unsigned m[16];
        for (int i = 0; i < 16; i++) {
            const unsigned char *c = msg + off + 4 * i;
            m[i] = (unsigned)c[0] | ((unsigned)c[1] << 8) | ((unsigned)c[2] << 16) | ((unsigned)c[3] << 24);
        }
        unsigned a = a0, b = b0, c = c0, d = d0;
        for (int i = 0; i < 64; i++) {
            unsigned f, g;
            if (i <= 15) { f = (b & c) | ((~b) & d); g = (unsigned)i; }
            else if (i <= 31) { f = (d & b) | ((~d) & c); g = (5u * (unsigned)i + 1u) % 16u; }
            else if (i <= 47) { f = b ^ c ^ d; g = (3u * (unsigned)i + 5u) % 16u; }
            else { f = c ^ (b | (~d)); g = (7u * (unsigned)i) % 16u; }
            unsigned sum = nv_rotl32(a + f + nv_md5_k[i] + m[g], (int)nv_md5_s[i]);
            unsigned temp = d; d = c; c = b; b = b + sum; a = temp;
        }
        a0 += a; b0 += b; c0 += c; d0 += d;
    }
    free(msg);
    unsigned words[4] = {a0, b0, c0, d0};
    for (int i = 0; i < 4; i++) {
        out[4 * i] = (unsigned char)words[i];
        out[4 * i + 1] = (unsigned char)(words[i] >> 8);
        out[4 * i + 2] = (unsigned char)(words[i] >> 16);
        out[4 * i + 3] = (unsigned char)(words[i] >> 24);
    }
}
/* splitmix64 PRNG (mirrors builtins_crypto.rs) */
unsigned long long nv_rng_state = 0;
int nv_rng_seeded = 0;
unsigned long long nv_splitmix64_next(unsigned long long *state) {
    *state += 0x9e3779b97f4a7c15ULL;
    unsigned long long z = *state;
    z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9ULL;
    z = (z ^ (z >> 27)) * 0x94d049bb133111ebULL;
    return z ^ (z >> 31);
}
unsigned long long nv_rng_next_u64(void) {
    if (!nv_rng_seeded) {
        unsigned long long nanos = (unsigned long long)time(NULL) * 1000000000ULL;
        nv_rng_state = nanos ^ 0x9e3779b97f4a7c15ULL;
        nv_rng_seeded = 1;
    }
    return nv_splitmix64_next(&nv_rng_state);
}
unsigned long long nv_rng_below_u64(unsigned long long span) {
    unsigned long long threshold = (0ULL - span) % span;
    for (;;) {
        unsigned long long r = nv_rng_next_u64();
        if (r >= threshold) return r % span;
    }
}

NvVal nv_bi_sha256(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("sha256", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("sha256", args[0], chk, line);
    unsigned char d[32];
    nv_sha256_bytes((const unsigned char *)s->data, s->len, d);
    NvBuf b;
    nv_buf_init(&b);
    nv_crypto_hex(d, 32, &b);
    return nv_val_str(nv_buf_finish(&b));
}
NvVal nv_bi_sha1(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("sha1", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("sha1", args[0], chk, line);
    unsigned char d[20];
    nv_sha1_bytes((const unsigned char *)s->data, s->len, d);
    NvBuf b;
    nv_buf_init(&b);
    nv_crypto_hex(d, 20, &b);
    return nv_val_str(nv_buf_finish(&b));
}
NvVal nv_bi_md5(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("md5", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("md5", args[0], chk, line);
    unsigned char d[16];
    nv_md5_bytes((const unsigned char *)s->data, s->len, d);
    NvBuf b;
    nv_buf_init(&b);
    nv_crypto_hex(d, 16, &b);
    return nv_val_str(nv_buf_finish(&b));
}
NvVal nv_bi_crc32(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("crc32", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("crc32", args[0], chk, line);
    unsigned crc = 0xffffffffu;
    for (long i = 0; i < s->len; i++) {
        crc ^= (unsigned char)s->data[i];
        for (int k = 0; k < 8; k++) crc = (crc & 1) ? (crc >> 1) ^ 0xedb88320u : crc >> 1;
    }
    return nv_int((long long)(~crc));
}
NvVal nv_bi_adler32(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("adler32", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("adler32", args[0], chk, line);
    unsigned a = 1, b = 0;
    for (long i = 0; i < s->len; i++) {
        a = (a + (unsigned char)s->data[i]) % 65521u;
        b = (b + a) % 65521u;
    }
    return nv_int((long long)((b << 16) | a));
}
NvVal nv_bi_hmac_sha256(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("hmac_sha256", argc, 2, chk, line);
    NvStr *key = nv_bi_need_str("hmac_sha256", args[0], chk, line);
    NvStr *msg = nv_bi_need_str("hmac_sha256", args[1], chk, line);
    unsigned char kblock[64];
    memset(kblock, 0, 64);
    if (key->len > 64) {
        nv_sha256_bytes((const unsigned char *)key->data, key->len, kblock);
    } else {
        memcpy(kblock, key->data, (size_t)key->len);
    }
    unsigned char *inner = (unsigned char *)nv_alloc((size_t)(64 + msg->len));
    for (int i = 0; i < 64; i++) inner[i] = kblock[i] ^ 0x36;
    memcpy(inner + 64, msg->data, (size_t)msg->len);
    unsigned char inner_hash[32];
    nv_sha256_bytes(inner, 64 + msg->len, inner_hash);
    unsigned char outer[96];
    for (int i = 0; i < 64; i++) outer[i] = kblock[i] ^ 0x5c;
    memcpy(outer + 64, inner_hash, 32);
    unsigned char digest[32];
    nv_sha256_bytes(outer, 96, digest);
    NvBuf b;
    nv_buf_init(&b);
    nv_crypto_hex(digest, 32, &b);
    return nv_val_str(nv_buf_finish(&b));
}
NvVal nv_bi_rand_seed(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("rand_seed", argc, 1, chk, line);
    long long n = nv_bi_need_int("rand_seed", args[0], chk, line);
    nv_rng_state = (unsigned long long)n;
    nv_rng_seeded = 1;
    return nv_nil();
}
NvVal nv_bi_rand_int(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("rand_int", argc, 2, chk, line);
    long long lo = nv_bi_need_int("rand_int", args[0], chk, line);
    long long hi = nv_bi_need_int("rand_int", args[1], chk, line);
    if (lo > hi) {
        nv_errorf(chk, line, "rand_int: empty range");
        return nv_nil();
    }
    if (lo == (-9223372036854775807LL - 1) && hi == 9223372036854775807LL)
        return nv_int((long long)nv_rng_next_u64());
    unsigned long long span = (unsigned long long)hi - (unsigned long long)lo + 1ULL;
    unsigned long long off = nv_rng_below_u64(span);
    return nv_int((long long)((unsigned long long)lo + off));
}
NvVal nv_bi_rand_float(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("rand_float", argc, 0, chk, line);
    (void)args;
    unsigned long long bits = nv_rng_next_u64() >> 11;
    double f = (double)bits * (1.0 / 9007199254740992.0);
    return nv_float(f);
}
NvVal nv_bi_rand_hex(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("rand_hex", argc, 1, chk, line);
    long long n = nv_bi_need_int("rand_hex", args[0], chk, line);
    if (n < 0) {
        nv_errorf(chk, line, "rand_hex expects a non-negative int, got %lld", n);
        return nv_nil();
    }
    if (n > 16777216) {
        nv_errorf(chk, line, "rand_hex: size %lld exceeds maximum of 16777216 bytes", n);
        return nv_nil();
    }
    NvBuf out;
    nv_buf_init(&out);
    long long made = 0;
    while (made < n) {
        unsigned long long word = nv_rng_next_u64();
        unsigned char bytes[8];
        for (int k = 0; k < 8; k++) bytes[k] = (unsigned char)(word >> (8 * k));
        long long take = n - made;
        if (take > 8) take = 8;
        nv_crypto_hex(bytes, (long)take, &out);
        made += take;
    }
    return nv_val_str(nv_buf_finish(&out));
}
NvVal nv_bi_rand_below(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("rand_below", argc, 1, chk, line);
    long long n = nv_bi_need_int("rand_below", args[0], chk, line);
    if (n <= 0) {
        nv_errorf(chk, line, "rand_below expects a positive bound, got %lld", n);
        return nv_nil();
    }
    return nv_int((long long)nv_rng_below_u64((unsigned long long)n));
}

/* ---- mathx builtins (mirror builtins_mathx.rs) ---- */
NvVal nv_mathx_unary(const char *name, int argc, NvVal *args, double (*op)(double), const char *chk, int line) {
    nv_bi_arity(name, argc, 1, chk, line);
    double x = nv_bi_need_num(name, args[0], chk, line);
    return nv_float(op(x));
}
double nv_mathx_deg(double x) { return x * (180.0 / 3.14159265358979323846); }
double nv_mathx_rad(double x) { return x * (3.14159265358979323846 / 180.0); }
NvVal nv_bi_sin(int argc, NvVal *args, const char *chk, int line) { return nv_mathx_unary("sin", argc, args, sin, chk, line); }
NvVal nv_bi_cos(int argc, NvVal *args, const char *chk, int line) { return nv_mathx_unary("cos", argc, args, cos, chk, line); }
NvVal nv_bi_tan(int argc, NvVal *args, const char *chk, int line) { return nv_mathx_unary("tan", argc, args, tan, chk, line); }
NvVal nv_bi_asin(int argc, NvVal *args, const char *chk, int line) { return nv_mathx_unary("asin", argc, args, asin, chk, line); }
NvVal nv_bi_acos(int argc, NvVal *args, const char *chk, int line) { return nv_mathx_unary("acos", argc, args, acos, chk, line); }
NvVal nv_bi_atan(int argc, NvVal *args, const char *chk, int line) { return nv_mathx_unary("atan", argc, args, atan, chk, line); }
NvVal nv_bi_ln(int argc, NvVal *args, const char *chk, int line) { return nv_mathx_unary("ln", argc, args, log, chk, line); }
NvVal nv_bi_log10(int argc, NvVal *args, const char *chk, int line) { return nv_mathx_unary("log10", argc, args, log10, chk, line); }
NvVal nv_bi_log2(int argc, NvVal *args, const char *chk, int line) { return nv_mathx_unary("log2", argc, args, log2, chk, line); }
NvVal nv_bi_exp(int argc, NvVal *args, const char *chk, int line) { return nv_mathx_unary("exp", argc, args, exp, chk, line); }
NvVal nv_bi_trunc(int argc, NvVal *args, const char *chk, int line) { return nv_mathx_unary("trunc", argc, args, trunc, chk, line); }
NvVal nv_bi_deg(int argc, NvVal *args, const char *chk, int line) { return nv_mathx_unary("deg", argc, args, nv_mathx_deg, chk, line); }
NvVal nv_bi_rad(int argc, NvVal *args, const char *chk, int line) { return nv_mathx_unary("rad", argc, args, nv_mathx_rad, chk, line); }
NvVal nv_bi_atan2(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("atan2", argc, 2, chk, line);
    double y = nv_bi_need_num("atan2", args[0], chk, line);
    double x = nv_bi_need_num("atan2", args[1], chk, line);
    return nv_float(atan2(y, x));
}
NvVal nv_bi_sign(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("sign", argc, 1, chk, line);
    double x = nv_bi_need_num("sign", args[0], chk, line);
    long long s = x > 0.0 ? 1 : (x < 0.0 ? -1 : 0);
    return nv_int(s);
}
NvVal nv_bi_clamp(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("clamp", argc, 3, chk, line);
    double x = nv_bi_need_num("clamp", args[0], chk, line);
    double lo = nv_bi_need_num("clamp", args[1], chk, line);
    double hi = nv_bi_need_num("clamp", args[2], chk, line);
    if (lo > hi) {
        nv_errorf(chk, line, "clamp: lo must not exceed hi");
        return nv_nil();
    }
    double r = x < lo ? lo : (x > hi ? hi : x);
    return nv_float(r);
}
NvVal nv_bi_lerp(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("lerp", argc, 3, chk, line);
    double a = nv_bi_need_num("lerp", args[0], chk, line);
    double b = nv_bi_need_num("lerp", args[1], chk, line);
    double t = nv_bi_need_num("lerp", args[2], chk, line);
    return nv_float(a + (b - a) * t);
}
NvVal nv_bi_hypot(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("hypot", argc, 2, chk, line);
    double a = nv_bi_need_num("hypot", args[0], chk, line);
    double b = nv_bi_need_num("hypot", args[1], chk, line);
    return nv_float(hypot(a, b));
}

/* ---- io builtins (mirror builtins_io.rs) + capability gates ---- */
int nv_caps_init = 0;
int nv_caps_fs = 1;
int nv_caps_net = 1;
void nv_caps_ensure(void) {
    if (nv_caps_init) return;
    nv_caps_init = 1;
    const char *sb = getenv("NOVA_SANDBOX");
    int open = !(sb != NULL && strcmp(sb, "1") == 0);
    nv_caps_fs = open;
    nv_caps_net = open;
}
/* Rust-style OS error text for the common cases (Windows wording). */
void nv_io_oserr(NvBuf *b, int err) {
    char tmp[512];
    switch (err) {
#ifdef ENOENT
        case ENOENT: nv_buf_puts(b, "The system cannot find the file specified. (os error 2)"); return;
#endif
#ifdef EACCES
        case EACCES: nv_buf_puts(b, "Access is denied. (os error 5)"); return;
#endif
#ifdef EEXIST
        case EEXIST: nv_buf_puts(b, "The file exists. (os error 183)"); return;
#endif
#ifdef ENOTDIR
        case ENOTDIR: nv_buf_puts(b, "The directory name is invalid. (os error 267)"); return;
#endif
#ifdef EISDIR
        case EISDIR: nv_buf_puts(b, "The handle is invalid. (os error 6)"); return;
#endif
        default:
            snprintf(tmp, sizeof tmp, "%s (os error %d)", strerror(err), err);
            nv_buf_puts(b, tmp);
            return;
    }
}
void nv_io_fs_gate(const char *name, const char *chk, int line) {
    nv_caps_ensure();
    if (!nv_caps_fs) nv_errorf(chk, line, "%s: io: disabled by NOVA_SANDBOX", name);
}
int nv_io_failed(FILE *f) { return f == NULL; }NvVal nv_bi_read_file(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("read_file", argc, 1, chk, line);
    nv_io_fs_gate("read_file", chk, line);
    if (nv_exc) return nv_nil();
    NvStr *path = nv_bi_need_str("read_file", args[0], chk, line);
    if (nv_exc) return nv_nil();
    FILE *f = fopen(path->data, "rb");
    if (!f) {
        NvBuf b;
        nv_buf_init(&b);
        nv_buf_puts(&b, "read_file: cannot read '");
        nv_buf_putn(&b, path->data, path->len);
        nv_buf_puts(&b, "': ");
        nv_io_oserr(&b, errno);
        nv_error_str(chk, line, nv_buf_finish(&b));
        return nv_nil();
    }
    NvBuf data;
    nv_buf_init(&data);
    char tmp[8192];
    size_t got;
    while ((got = fread(tmp, 1, sizeof tmp, f)) > 0) nv_buf_putn(&data, tmp, (long)got);
    int rerr = ferror(f);
    fclose(f);
    if (rerr) {
        NvBuf b;
        nv_buf_init(&b);
        nv_buf_puts(&b, "read_file: cannot read '");
        nv_buf_putn(&b, path->data, path->len);
        nv_buf_puts(&b, "': ");
        nv_io_oserr(&b, errno);
        nv_error_str(chk, line, nv_buf_finish(&b));
        return nv_nil();
    }
    if (!nv_utf8_valid(data.data, data.len)) {
        NvBuf b;
        nv_buf_init(&b);
        nv_buf_puts(&b, "read_file: cannot read '");
        nv_buf_putn(&b, path->data, path->len);
        nv_buf_puts(&b, "': stream did not contain valid UTF-8");
        nv_error_str(chk, line, nv_buf_finish(&b));
        return nv_nil();
    }
    return nv_val_str(nv_buf_finish(&data));
}
NvVal nv_bi_write_file(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("write_file", argc, 2, chk, line);
    nv_io_fs_gate("write_file", chk, line);
    if (nv_exc) return nv_nil();
    NvStr *path = nv_bi_need_str("write_file", args[0], chk, line);
    NvStr *content = nv_bi_need_str("write_file", args[1], chk, line);
    if (nv_exc) return nv_nil();
    FILE *f = fopen(path->data, "wb");
    if (!f) {
        NvBuf b;
        nv_buf_init(&b);
        nv_buf_puts(&b, "write_file: cannot write '");
        nv_buf_putn(&b, path->data, path->len);
        nv_buf_puts(&b, "': ");
        nv_io_oserr(&b, errno);
        nv_error_str(chk, line, nv_buf_finish(&b));
        return nv_nil();
    }
    if (content->len > 0) fwrite(content->data, 1, (size_t)content->len, f);
    int werr = ferror(f);
    fclose(f);
    if (werr) {
        NvBuf b;
        nv_buf_init(&b);
        nv_buf_puts(&b, "write_file: cannot write '");
        nv_buf_putn(&b, path->data, path->len);
        nv_buf_puts(&b, "': ");
        nv_io_oserr(&b, errno);
        nv_error_str(chk, line, nv_buf_finish(&b));
        return nv_nil();
    }
    return nv_nil();
}
NvVal nv_bi_append_file(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("append_file", argc, 2, chk, line);
    nv_io_fs_gate("append_file", chk, line);
    if (nv_exc) return nv_nil();
    NvStr *path = nv_bi_need_str("append_file", args[0], chk, line);
    NvStr *content = nv_bi_need_str("append_file", args[1], chk, line);
    if (nv_exc) return nv_nil();
    FILE *f = fopen(path->data, "ab");
    if (!f) {
        NvBuf b;
        nv_buf_init(&b);
        nv_buf_puts(&b, "append_file: cannot open '");
        nv_buf_putn(&b, path->data, path->len);
        nv_buf_puts(&b, "': ");
        nv_io_oserr(&b, errno);
        nv_error_str(chk, line, nv_buf_finish(&b));
        return nv_nil();
    }
    if (content->len > 0) fwrite(content->data, 1, (size_t)content->len, f);
    int werr = ferror(f);
    fclose(f);
    if (werr) {
        NvBuf b;
        nv_buf_init(&b);
        nv_buf_puts(&b, "append_file: cannot write '");
        nv_buf_putn(&b, path->data, path->len);
        nv_buf_puts(&b, "': ");
        nv_io_oserr(&b, errno);
        nv_error_str(chk, line, nv_buf_finish(&b));
        return nv_nil();
    }
    return nv_nil();
}
NvVal nv_bi_file_exists(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("file_exists", argc, 1, chk, line);
    NvStr *path = nv_bi_need_str("file_exists", args[0], chk, line);
    if (nv_exc) return nv_nil();
#ifdef _WIN32
    return nv_bool(_access(path->data, 0) == 0);
#else
    FILE *f = fopen(path->data, "rb");
    if (f) { fclose(f); return nv_bool(1); }
    return nv_bool(0);
#endif
}
NvVal nv_bi_remove_file(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("remove_file", argc, 1, chk, line);
    nv_io_fs_gate("remove_file", chk, line);
    if (nv_exc) return nv_nil();
    NvStr *path = nv_bi_need_str("remove_file", args[0], chk, line);
    if (nv_exc) return nv_nil();
    if (remove(path->data) != 0) {
        if (errno == ENOENT) return nv_bool(0);
        NvBuf b;
        nv_buf_init(&b);
        nv_buf_puts(&b, "remove_file: cannot remove '");
        nv_buf_putn(&b, path->data, path->len);
        nv_buf_puts(&b, "': ");
        nv_io_oserr(&b, errno);
        nv_error_str(chk, line, nv_buf_finish(&b));
        return nv_nil();
    }
    return nv_bool(1);
}
int nv_io_name_cmp(const void *a, const void *b) {
    const char *x = *(const char *const *)a;
    const char *y = *(const char *const *)b;
    const unsigned char *p = (const unsigned char *)x, *q = (const unsigned char *)y;
    while (*p && *p == *q) { p++; q++; }
    return (int)*p - (int)*q;
}
NvVal nv_bi_list_dir(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("list_dir", argc, 1, chk, line);
    nv_io_fs_gate("list_dir", chk, line);
    if (nv_exc) return nv_nil();
    NvStr *path = nv_bi_need_str("list_dir", args[0], chk, line);
    if (nv_exc) return nv_nil();
#ifdef _WIN32
    char pattern[4096];
    long plen = path->len;
    int needs_sep = !(plen > 0 && (path->data[plen - 1] == '\\' || path->data[plen - 1] == '/'));
    snprintf(pattern, sizeof pattern, "%s%s*", path->data, needs_sep ? "\\" : "");
    struct _finddata_t fd;
    intptr_t h = _findfirst(pattern, &fd);
    if (h == -1) {
        NvBuf b;
        nv_buf_init(&b);
        nv_buf_puts(&b, "list_dir: cannot read '");
        nv_buf_putn(&b, path->data, path->len);
        nv_buf_puts(&b, "': ");
        nv_io_oserr(&b, errno);
        nv_error_str(chk, line, nv_buf_finish(&b));
        return nv_nil();
    }
    NvBuf names;
    nv_buf_init(&names);
    long count = 0;
    do {
        if (strcmp(fd.name, ".") == 0 || strcmp(fd.name, "..") == 0) continue;
        nv_buf_putn(&names, fd.name, (long)strlen(fd.name) + 1);
        count++;
    } while (_findnext(h, &fd) == 0);
    _findclose(h);
    const char **list = (const char **)nv_alloc(sizeof(char *) * (size_t)(count > 0 ? count : 1));
    long k = 0;
    for (long off = 0; off < names.len;) {
        list[k++] = names.data + off;
        off += (long)strlen(names.data + off) + 1;
    }
    qsort(list, (size_t)count, sizeof(char *), nv_io_name_cmp);
    NvArr *a = nv_arr_new(count);
    for (long i = 0; i < count; i++) nv_arr_push(a, nv_str_from_cstr(list[i]));
    return nv_val_arr(a);
#else
    NvBuf names;
    nv_buf_init(&names);
    long count = 0;
    DIR *d = opendir(path->data);
    if (!d) {
        NvBuf b;
        nv_buf_init(&b);
        nv_buf_puts(&b, "list_dir: cannot read '");
        nv_buf_putn(&b, path->data, path->len);
        nv_buf_puts(&b, "': ");
        nv_io_oserr(&b, errno);
        nv_error_str(chk, line, nv_buf_finish(&b));
        return nv_nil();
    }
    struct dirent *e;
    while ((e = readdir(d)) != NULL) {
        if (strcmp(e->d_name, ".") == 0 || strcmp(e->d_name, "..") == 0) continue;
        nv_buf_putn(&names, e->d_name, (long)strlen(e->d_name) + 1);
        count++;
    }
    closedir(d);
    const char **list = (const char **)nv_alloc(sizeof(char *) * (size_t)(count > 0 ? count : 1));
    long k = 0;
    for (long off = 0; off < names.len;) {
        list[k++] = names.data + off;
        off += (long)strlen(names.data + off) + 1;
    }
    qsort(list, (size_t)count, sizeof(char *), nv_io_name_cmp);
    NvArr *a = nv_arr_new(count);
    for (long i = 0; i < count; i++) nv_arr_push(a, nv_str_from_cstr(list[i]));
    return nv_val_arr(a);
#endif
}
NvVal nv_bi_read_line(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("read_line", argc, 0, chk, line);
    (void)args;
    NvBuf b;
    nv_buf_init(&b);
    int c;
    int any = 0;
    while ((c = fgetc(stdin)) != EOF) {
        any = 1;
        nv_buf_putc(&b, (char)c);
        if (c == '\n') break;
    }
    if (!any) return nv_nil();
    while (b.len > 0 && (b.data[b.len - 1] == '\n' || b.data[b.len - 1] == '\r')) b.len--;
    b.data[b.len] = '\0';
    return nv_val_str(nv_buf_finish(&b));
}
NvVal nv_bi_read_all(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("read_all", argc, 0, chk, line);
    (void)args;
    NvBuf b;
    nv_buf_init(&b);
    char tmp[8192];
    size_t got;
    while ((got = fread(tmp, 1, sizeof tmp, stdin)) > 0) nv_buf_putn(&b, tmp, (long)got);
    if (!nv_utf8_valid(b.data, b.len)) {
        nv_errorf(chk, line, "read_all: stream did not contain valid UTF-8");
        return nv_nil();
    }
    return nv_val_str(nv_buf_finish(&b));
}
int nv_argc = 0;
char **nv_argv = NULL;
NvVal nv_bi_args(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("args", argc, 0, chk, line);
    (void)args;
    NvArr *a = nv_arr_new(4);
    for (int i = 1; i < nv_argc; i++) nv_arr_push(a, nv_str_from_cstr(nv_argv[i]));
    return nv_val_arr(a);
}
NvVal nv_bi_exit(int argc, NvVal *args, const char *chk, int line) {
    if (argc > 1) {
        nv_errorf(chk, line, "exit expects 0 or 1 argument(s)");
        return nv_nil();
    }
    long long code = 0;
    if (argc == 1) {
        if (args[0].tag != NV_INT) {
            nv_errorf(chk, line, "exit expects an int code, got %s", nv_type_name(args[0]));
            return nv_nil();
        }
        code = args[0].u.i;
    }
    fflush(stdout);
    exit((int)code);
    return nv_nil();
}
NvVal nv_bi_cwd(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("cwd", argc, 0, chk, line);
    (void)args;
    char buf[4096];
    if (!getcwd(buf, sizeof buf)) {
        nv_errorf(chk, line, "cwd: %s (os error %d)", strerror(errno), errno);
        return nv_nil();
    }
    long n = (long)strlen(buf);
    for (long k = 0; k < n; k++) if (buf[k] == '/') buf[k] = '\\';
    return nv_str_lit(buf, n);
}
int nv_io_mkdir_all(const char *path) {
    long len = (long)strlen(path);
    char *tmp = (char *)nv_alloc((size_t)len + 1);
    memcpy(tmp, path, (size_t)len + 1);
    for (long k = 1; k <= len; k++) {
        if (k == len || tmp[k] == '\\' || tmp[k] == '/') {
            char saved = tmp[k];
            tmp[k] = '\0';
            if (!(k == 2 && tmp[1] == ':')) {
#ifdef _WIN32
                _mkdir(tmp);
#else
                mkdir(tmp, 0777);
#endif
            }
            tmp[k] = saved;
        }
    }
    free(tmp);
#ifdef _WIN32
    if (_access(path, 0) != 0) return errno;
#else
    if (access(path, F_OK) != 0) return errno;
#endif
    return 0;
}
NvVal nv_bi_mkdir(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("mkdir", argc, 1, chk, line);
    nv_io_fs_gate("mkdir", chk, line);
    if (nv_exc) return nv_nil();
    NvStr *path = nv_bi_need_str("mkdir", args[0], chk, line);
    if (nv_exc) return nv_nil();
    int err = nv_io_mkdir_all(path->data);
    if (err != 0) {
        NvBuf b;
        nv_buf_init(&b);
        nv_buf_puts(&b, "mkdir: cannot create '");
        nv_buf_putn(&b, path->data, path->len);
        nv_buf_puts(&b, "': ");
        nv_io_oserr(&b, err);
        nv_error_str(chk, line, nv_buf_finish(&b));
        return nv_nil();
    }
    return nv_nil();
}
NvVal nv_bi_temp_dir(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("temp_dir", argc, 0, chk, line);
    (void)args;
    const char *t = getenv("TMP");
    if (!t) t = getenv("TEMP");
    if (!t) t = "C:\\Windows\\Temp";
    NvBuf b;
    nv_buf_init(&b);
    nv_buf_puts(&b, t);
    if (b.len == 0 || (b.data[b.len - 1] != '\\' && b.data[b.len - 1] != '/')) nv_buf_putc(&b, '\\');
    return nv_val_str(nv_buf_finish(&b));
}

/* ---- re builtins (mirror builtins_re.rs): backtracking regex engine ---- */
#define NV_RE_CHAR 0
#define NV_RE_RANGE 1
#define NV_RE_DIGIT 2
#define NV_RE_WORD 3
#define NV_RE_SPACE 4
#define NV_RE_NDIGIT 5
#define NV_RE_NWORD 6
#define NV_RE_NSPACE 7
typedef struct { int kind; int ch; int lo, hi; } NvReItem;

#define NV_REI_CHAR 0
#define NV_REI_ANY 1
#define NV_REI_CLASS 2
#define NV_REI_START 3
#define NV_REI_END 4
#define NV_REI_SAVE 5
#define NV_REI_SPLIT 6
#define NV_REI_JMP 7
#define NV_REI_MATCH 8
typedef struct {
    int kind;
    int ch;
    int neg;
    NvReItem *items;
    long nitems;
    long a, b;
} NvReInst;
typedef struct { NvReInst *insts; long ninst; long ngroups; } NvReProg;

#define NV_RE_NODE_CHAR 0
#define NV_RE_NODE_ANY 1
#define NV_RE_NODE_CLASS 2
#define NV_RE_NODE_START 3
#define NV_RE_NODE_END 4
#define NV_RE_NODE_CONCAT 5
#define NV_RE_NODE_ALT 6
#define NV_RE_NODE_GROUP 7
#define NV_RE_NODE_NONCAP 8
#define NV_RE_NODE_REPEAT 9
typedef struct NvReNode NvReNode;
struct NvReNode {
    int kind;
    int ch;
    int neg;
    NvReItem *items;
    long nitems;
    NvReNode **kids;
    long nkids;
    NvReNode *inner;
    long group;
    long rmin, rmax; /* rmax < 0 means unbounded */
    int greedy;
};
typedef struct {
    int *chars;
    long len;
    long pos;
    long groups;
} NvReParser;
#define NV_RE_STEP_LIMIT 1000000L
#define NV_RE_MAX_REPEAT 1000L

NvReNode *nv_re_node(int kind) {
    NvReNode *n = (NvReNode *)nv_alloc(sizeof(NvReNode));
    memset(n, 0, sizeof *n);
    n->kind = kind;
    n->rmax = -1;
    return n;
}
void nv_re_err(NvReParser *p, const char *msg, const char *chk, int line) {
    nv_errorf(chk, line, "re: %s at char %ld", msg, p->pos);
}
int nv_re_peek(NvReParser *p) { return p->pos < p->len ? p->chars[p->pos] : -1; }
int nv_re_eat(NvReParser *p, int c) {
    if (nv_re_peek(p) == c) { p->pos++; return 1; }
    return 0;
}
void nv_re_kids_push(NvReNode *n, NvReNode *kid) {
    n->kids = (NvReNode **)nv_realloc(n->kids, sizeof(NvReNode *) * (size_t)(n->nkids + 1));
    n->kids[n->nkids++] = kid;
}
long nv_re_parse_uint(NvReParser *p) {
    long start = p->pos;
    while (p->pos < p->len && p->chars[p->pos] >= '0' && p->chars[p->pos] <= '9') p->pos++;
    if (p->pos == start) return -1;
    unsigned long long v = 0;
    for (long i = start; i < p->pos; i++) {
        v = v * 10ULL + (unsigned long long)(p->chars[i] - '0');
        if (v > 4294967295ULL) return -1; /* u32 overflow -> not a repetition */
    }
    return (long)v;
}
NvReNode *nv_re_parse_alt(NvReParser *p, const char *chk, int line);
NvReNode *nv_re_parse_repeat(NvReParser *p, const char *chk, int line);
NvReNode *nv_re_parse_class(NvReParser *p, const char *chk, int line) {
    int neg = nv_re_eat(p, '^');
    NvReNode *n = nv_re_node(NV_RE_NODE_CLASS);
    n->neg = neg;
    int first = 1;
    for (;;) {
        int c = nv_re_peek(p);
        if (c < 0) { nv_re_err(p, "unterminated character class", chk, line); return NULL; }
        if (c == ']' && !first) { p->pos++; break; }
        first = 0;
        p->pos++;
        NvReItem item;
        memset(&item, 0, sizeof item);
        if (c == '\\') {
            int e = nv_re_peek(p);
            if (e < 0) { nv_re_err(p, "trailing backslash", chk, line); return NULL; }
            p->pos++;
            switch (e) {
                case 'd': item.kind = NV_RE_DIGIT; break;
                case 'w': item.kind = NV_RE_WORD; break;
                case 's': item.kind = NV_RE_SPACE; break;
                case 'D': item.kind = NV_RE_NDIGIT; break;
                case 'W': item.kind = NV_RE_NWORD; break;
                case 'S': item.kind = NV_RE_NSPACE; break;
                case 'n': item.kind = NV_RE_CHAR; item.ch = '\n'; break;
                case 't': item.kind = NV_RE_CHAR; item.ch = '\t'; break;
                case 'r': item.kind = NV_RE_CHAR; item.ch = '\r'; break;
                default: item.kind = NV_RE_CHAR; item.ch = e; break;
            }
        } else {
            item.kind = NV_RE_CHAR;
            item.ch = c;
        }
        if (item.kind == NV_RE_CHAR && nv_re_peek(p) == '-' &&
            (p->pos + 1 < p->len ? p->chars[p->pos + 1] != ']' : 0)) {
            p->pos++; /* '-' */
            int hi = p->chars[p->pos];
            p->pos++;
            if (hi < item.ch) { nv_re_err(p, "invalid character range", chk, line); return NULL; }
            NvReItem r;
            r.kind = NV_RE_RANGE;
            r.ch = 0;
            r.lo = item.ch;
            r.hi = hi;
            n->items = (NvReItem *)nv_realloc(n->items, sizeof(NvReItem) * (size_t)(n->nitems + 1));
            n->items[n->nitems++] = r;
            continue;
        }
        n->items = (NvReItem *)nv_realloc(n->items, sizeof(NvReItem) * (size_t)(n->nitems + 1));
        n->items[n->nitems++] = item;
    }
    return n;
}
NvReNode *nv_re_parse_concat(NvReParser *p, const char *chk, int line) {
    NvReNode *n = nv_re_node(NV_RE_NODE_CONCAT);
    for (;;) {
        int c = nv_re_peek(p);
        if (c < 0 || c == '|' || c == ')') break;
        NvReNode *r = nv_re_parse_repeat(p, chk, line);
        if (!r) return NULL;
        nv_re_kids_push(n, r);
    }
    return n;
}
NvReNode *nv_re_parse_atom(NvReParser *p, const char *chk, int line) {
    int c = nv_re_peek(p);
    if (c < 0) return nv_re_node(NV_RE_NODE_CONCAT); /* end of concat marker */
    p->pos++;
    if (c == '(') {
        int capturing = 1;
        if (nv_re_peek(p) == '?') {
            if (p->pos + 1 < p->len && p->chars[p->pos + 1] == ':') {
                p->pos += 2;
                capturing = 0;
            } else {
                nv_re_err(p, "unsupported group syntax (only (..) and (?:..))", chk, line);
                return NULL;
            }
        }
        NvReNode *inner = nv_re_parse_alt(p, chk, line);
        if (!inner) return NULL;
        if (!nv_re_eat(p, ')')) { nv_re_err(p, "missing ')'", chk, line); return NULL; }
        if (capturing) {
            p->groups++;
            NvReNode *g = nv_re_node(NV_RE_NODE_GROUP);
            g->inner = inner;
            g->group = p->groups;
            return g;
        } else {
            NvReNode *g = nv_re_node(NV_RE_NODE_NONCAP);
            g->inner = inner;
            return g;
        }
    }
    if (c == '[') return nv_re_parse_class(p, chk, line);
    if (c == '.') return nv_re_node(NV_RE_NODE_ANY);
    if (c == '^') return nv_re_node(NV_RE_NODE_START);
    if (c == '$') return nv_re_node(NV_RE_NODE_END);
    if (c == '\\') {
        int e = nv_re_peek(p);
        if (e < 0) { nv_re_err(p, "trailing backslash", chk, line); return NULL; }
        p->pos++;
        if (e == 'd' || e == 'w' || e == 's' || e == 'D' || e == 'W' || e == 'S') {
            NvReNode *n = nv_re_node(NV_RE_NODE_CLASS);
            NvReItem it;
            memset(&it, 0, sizeof it);
            if (e == 'd') it.kind = NV_RE_DIGIT;
            else if (e == 'w') it.kind = NV_RE_WORD;
            else if (e == 's') it.kind = NV_RE_SPACE;
            else if (e == 'D') it.kind = NV_RE_NDIGIT;
            else if (e == 'W') it.kind = NV_RE_NWORD;
            else it.kind = NV_RE_NSPACE;
            n->items = (NvReItem *)nv_alloc(sizeof(NvReItem));
            n->items[0] = it;
            n->nitems = 1;
            return n;
        }
        NvReNode *n = nv_re_node(NV_RE_NODE_CHAR);
        n->ch = e == 'n' ? '\n' : (e == 't' ? '\t' : (e == 'r' ? '\r' : e));
        return n;
    }
    if (c == '*' || c == '+' || c == '?') {
        nv_re_err(p, "nothing to repeat", chk, line);
        return NULL;
    }
    if (c == ')') {
        nv_re_err(p, "unmatched ')'", chk, line);
        return NULL;
    }
    NvReNode *n = nv_re_node(NV_RE_NODE_CHAR);
    n->ch = c;
    return n;
}
NvReNode *nv_re_parse_repeat(NvReParser *p, const char *chk, int line) {
    NvReNode *atom = nv_re_parse_atom(p, chk, line);
    if (!atom) return NULL;
    long min, max; /* max -1 = unbounded */
    int c = nv_re_peek(p);
    if (c == '*') { p->pos++; min = 0; max = -1; }
    else if (c == '+') { p->pos++; min = 1; max = -1; }
    else if (c == '?') { p->pos++; min = 0; max = 1; }
    else if (c == '{') {
        long save = p->pos;
        p->pos++;
        long n = nv_re_parse_uint(p);
        if (n < 0) { p->pos = save; return atom; }
        if (nv_re_eat(p, '}')) { min = n; max = n; }
        else if (nv_re_eat(p, ',')) {
            if (nv_re_eat(p, '}')) { min = n; max = -1; }
            else {
                long k = nv_re_parse_uint(p);
                if (k >= 0 && nv_re_eat(p, '}')) { min = n; max = k; }
                else { p->pos = save; return atom; }
            }
        } else { p->pos = save; return atom; }
    } else {
        return atom;
    }
    if (min > NV_RE_MAX_REPEAT || (max >= 0 && max > NV_RE_MAX_REPEAT)) {
        nv_re_err(p, "repetition count too large", chk, line);
        return NULL;
    }
    if (max >= 0 && max < min) {
        nv_re_err(p, "repetition max is smaller than min", chk, line);
        return NULL;
    }
    int greedy = !nv_re_eat(p, '?');
    NvReNode *r = nv_re_node(NV_RE_NODE_REPEAT);
    r->inner = atom;
    r->rmin = min;
    r->rmax = max;
    r->greedy = greedy;
    return r;
}
NvReNode *nv_re_parse_alt(NvReParser *p, const char *chk, int line) {
    NvReNode *first = nv_re_parse_concat(p, chk, line);
    if (!first) return NULL;
    NvReNode *alt = NULL;
    while (nv_re_eat(p, '|')) {
        if (!alt) {
            alt = nv_re_node(NV_RE_NODE_ALT);
            nv_re_kids_push(alt, first);
        }
        NvReNode *br = nv_re_parse_concat(p, chk, line);
        if (!br) return NULL;
        nv_re_kids_push(alt, br);
    }
    return alt ? alt : first;
}

typedef struct { NvReInst *insts; long len; long cap; } NvReEmit;
long nv_re_emit(NvReEmit *e, NvReInst in) {
    if (e->len == e->cap) {
        e->cap = e->cap ? e->cap * 2 : 16;
        e->insts = (NvReInst *)nv_realloc(e->insts, sizeof(NvReInst) * (size_t)e->cap);
    }
    e->insts[e->len] = in;
    return e->len++;
}
NvReInst nv_re_inst(int kind) {
    NvReInst in;
    memset(&in, 0, sizeof in);
    in.kind = kind;
    return in;
}
void nv_re_compile(NvReEmit *e, NvReNode *n) {
    switch (n->kind) {
        case NV_RE_NODE_CHAR: {
            NvReInst in = nv_re_inst(NV_REI_CHAR);
            in.ch = n->ch;
            nv_re_emit(e, in);
            break;
        }
        case NV_RE_NODE_ANY: nv_re_emit(e, nv_re_inst(NV_REI_ANY)); break;
        case NV_RE_NODE_CLASS: {
            NvReInst in = nv_re_inst(NV_REI_CLASS);
            in.neg = n->neg;
            in.items = n->items;
            in.nitems = n->nitems;
            nv_re_emit(e, in);
            break;
        }
        case NV_RE_NODE_START: nv_re_emit(e, nv_re_inst(NV_REI_START)); break;
        case NV_RE_NODE_END: nv_re_emit(e, nv_re_inst(NV_REI_END)); break;
        case NV_RE_NODE_CONCAT:
            for (long i = 0; i < n->nkids; i++) nv_re_compile(e, n->kids[i]);
            break;
        case NV_RE_NODE_ALT: {
            long *jump_ends = NULL;
            long nje = 0;
            for (long i = 0; i < n->nkids; i++) {
                if (i + 1 < n->nkids) {
                    long split = nv_re_emit(e, nv_re_inst(NV_REI_SPLIT));
                    long body = e->len;
                    nv_re_compile(e, n->kids[i]);
                    long jmp = nv_re_emit(e, nv_re_inst(NV_REI_JMP));
                    jump_ends = (long *)nv_realloc(jump_ends, sizeof(long) * (size_t)(nje + 1));
                    jump_ends[nje++] = jmp;
                    long next = e->len;
                    e->insts[split].a = body;
                    e->insts[split].b = next;
                } else {
                    nv_re_compile(e, n->kids[i]);
                }
            }
            long end = e->len;
            for (long k = 0; k < nje; k++) e->insts[jump_ends[k]].a = end;
            break;
        }
        case NV_RE_NODE_GROUP: {
            NvReInst s0 = nv_re_inst(NV_REI_SAVE);
            s0.a = 2 * n->group;
            nv_re_emit(e, s0);
            nv_re_compile(e, n->inner);
            NvReInst s1 = nv_re_inst(NV_REI_SAVE);
            s1.a = 2 * n->group + 1;
            nv_re_emit(e, s1);
            break;
        }
        case NV_RE_NODE_NONCAP:
            nv_re_compile(e, n->inner);
            break;
        case NV_RE_NODE_REPEAT: {
            long min = n->rmin, max = n->rmax;
            for (long k = 0; k < min; k++) nv_re_compile(e, n->inner);
            if (max < 0) {
                long l1 = nv_re_emit(e, nv_re_inst(NV_REI_SPLIT));
                long body = e->len;
                nv_re_compile(e, n->inner);
                NvReInst j = nv_re_inst(NV_REI_JMP);
                j.a = l1;
                nv_re_emit(e, j);
                long end = e->len;
                e->insts[l1].a = n->greedy ? body : end;
                e->insts[l1].b = n->greedy ? end : body;
            } else {
                long extra = max - min;
                long *splits = extra > 0 ? (long *)nv_alloc(sizeof(long) * (size_t)extra) : NULL;
                for (long k = 0; k < extra; k++) {
                    splits[k] = nv_re_emit(e, nv_re_inst(NV_REI_SPLIT));
                    nv_re_compile(e, n->inner);
                }
                long end = e->len;
                for (long k = 0; k < extra; k++) {
                    e->insts[splits[k]].a = n->greedy ? splits[k] + 1 : end;
                    e->insts[splits[k]].b = n->greedy ? end : splits[k] + 1;
                }
            }
            break;
        }
    }
}
void nv_re_compile_pattern(NvReProg *prog, int *chars, long len, const char *chk, int line) {
    NvReParser p;
    p.chars = chars;
    p.len = len;
    p.pos = 0;
    p.groups = 0;
    NvReNode *node = nv_re_parse_alt(&p, chk, line);
    prog->insts = NULL;
    prog->ninst = 0;
    prog->ngroups = 0;
    if (!node) return;
    if (p.pos < p.len) {
        nv_re_err(&p, "unmatched ')'", chk, line);
        return;
    }
    NvReEmit e;
    e.insts = NULL;
    e.len = 0;
    e.cap = 0;
    NvReInst s0 = nv_re_inst(NV_REI_SAVE);
    s0.a = 0;
    nv_re_emit(&e, s0);
    nv_re_compile(&e, node);
    NvReInst s1 = nv_re_inst(NV_REI_SAVE);
    s1.a = 1;
    nv_re_emit(&e, s1);
    nv_re_emit(&e, nv_re_inst(NV_REI_MATCH));
    prog->insts = e.insts;
    prog->ninst = e.len;
    prog->ngroups = p.groups;
}
int nv_re_class_matches(NvReItem *items, long n, int c) {
    for (long i = 0; i < n; i++) {
        NvReItem *it = &items[i];
        switch (it->kind) {
            case NV_RE_CHAR: if (it->ch == c) return 1; break;
            case NV_RE_RANGE: if (it->lo <= c && c <= it->hi) return 1; break;
            case NV_RE_DIGIT: if (c >= '0' && c <= '9') return 1; break;
            case NV_RE_WORD:
                if ((c >= '0' && c <= '9') || (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || c == '_') return 1;
                break;
            case NV_RE_SPACE: if (nv_is_ws_cp(c)) return 1; break;
            case NV_RE_NDIGIT: if (!(c >= '0' && c <= '9')) return 1; break;
            case NV_RE_NWORD:
                if (!((c >= '0' && c <= '9') || (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || c == '_')) return 1;
                break;
            case NV_RE_NSPACE: if (!nv_is_ws_cp(c)) return 1; break;
        }
    }
    return 0;
}
typedef struct { long pc, pos, undo; } NvReFrame;
typedef struct { long slot; long old; } NvReUndo;
typedef struct {
    NvReFrame *stack;
    long sp, scap;
    NvReUndo *undo;
    long ulen, ucap;
    long *slots;
} NvReCtx;
int nv_re_fail(NvReCtx *c, long *pc, long *pos) {
    if (c->sp == 0) return 1;
    NvReFrame f = c->stack[--c->sp];
    while (c->ulen > f.undo) {
        NvReUndo u = c->undo[--c->ulen];
        c->slots[u.slot] = u.old;
    }
    *pc = f.pc;
    *pos = f.pos;
    return 0;
}
/* 1 = match, 0 = no match, -1 = step limit */
int nv_re_exec(NvReProg *prog, int *text, long tlen, long start, long *out_end, long *slots) {
    NvReCtx c;
    c.stack = NULL; c.sp = 0; c.scap = 0;
    c.undo = NULL; c.ulen = 0; c.ucap = 0;
    c.slots = slots;
    long nslots = 2 * (prog->ngroups + 1);
    for (long i = 0; i < nslots; i++) slots[i] = -1;
    long pc = 0, pos = start;
    long steps = 0;
    for (;;) {
        steps++;
        if (steps > NV_RE_STEP_LIMIT) return -1;
        NvReInst *in = &prog->insts[pc];
        switch (in->kind) {
            case NV_REI_CHAR:
                if (pos < tlen && text[pos] == in->ch) { pos++; pc++; }
                else if (nv_re_fail(&c, &pc, &pos)) return 0;
                break;
            case NV_REI_ANY:
                if (pos < tlen && text[pos] != '\n') { pos++; pc++; }
                else if (nv_re_fail(&c, &pc, &pos)) return 0;
                break;
            case NV_REI_CLASS: {
                int ok = pos < tlen && (in->neg ? !nv_re_class_matches(in->items, in->nitems, text[pos])
                                               : nv_re_class_matches(in->items, in->nitems, text[pos]));
                if (ok) { pos++; pc++; }
                else if (nv_re_fail(&c, &pc, &pos)) return 0;
                break;
            }
            case NV_REI_START:
                if (pos == 0) pc++;
                else if (nv_re_fail(&c, &pc, &pos)) return 0;
                break;
            case NV_REI_END:
                if (pos == tlen) pc++;
                else if (nv_re_fail(&c, &pc, &pos)) return 0;
                break;
            case NV_REI_SAVE: {
                if (c.ulen == c.ucap) {
                    c.ucap = c.ucap ? c.ucap * 2 : 16;
                    c.undo = (NvReUndo *)nv_realloc(c.undo, sizeof(NvReUndo) * (size_t)c.ucap);
                }
                c.undo[c.ulen].slot = in->a;
                c.undo[c.ulen].old = slots[in->a];
                c.ulen++;
                slots[in->a] = pos;
                pc++;
                break;
            }
            case NV_REI_SPLIT:
                if (c.sp == c.scap) {
                    c.scap = c.scap ? c.scap * 2 : 16;
                    c.stack = (NvReFrame *)nv_realloc(c.stack, sizeof(NvReFrame) * (size_t)c.scap);
                }
                c.stack[c.sp].pc = in->b;
                c.stack[c.sp].pos = pos;
                c.stack[c.sp].undo = c.ulen;
                c.sp++;
                pc = in->a;
                break;
            case NV_REI_JMP:
                pc = in->a;
                break;
            case NV_REI_MATCH:
                *out_end = pos;
                return 1;
        }
    }
}
/* 1 = found (start,end,slots filled), 0 = none, -1 = step limit */
int nv_re_search(NvReProg *prog, int *text, long tlen, long from, long *out_start, long *out_end, long *slots) {
    for (long start = from; start <= tlen; start++) {
        long end;
        int r = nv_re_exec(prog, text, tlen, start, &end, slots);
        if (r < 0) return -1;
        if (r > 0) { *out_start = start; *out_end = end; return 1; }
    }
    return 0;
}
/* Decode an NvStr into codepoints plus byte offsets (boff has len+1 entries). */
void nv_re_text(NvStr *s, int **out_cp, long **out_boff, long *out_len) {
    long cap = s->len + 1;
    int *cp = (int *)nv_alloc(sizeof(int) * (size_t)cap);
    long *boff = (long *)nv_alloc(sizeof(long) * (size_t)(cap + 1));
    long n = 0, i = 0;
    while (i < s->len) {
        long next;
        boff[n] = i;
        cp[n] = nv_utf8_decode((const unsigned char *)s->data, s->len, i, &next);
        n++;
        i = next;
    }
    boff[n] = s->len;
    *out_cp = cp;
    *out_boff = boff;
    *out_len = n;
}
NvStr *nv_re_slice(NvStr *s, long *boff, long a, long b) {
    return nv_str_new(s->data + boff[a], boff[b] - boff[a]);
}
void nv_re_need( const char *name, NvVal *args, int argc, NvReProg *prog, NvStr **text, const char *chk, int line) {
    nv_bi_arity(name, argc, 2, chk, line);
    if (nv_exc) return;
    NvStr *pat = nv_bi_need_str(name, args[0], chk, line);
    NvStr *t = nv_bi_need_str(name, args[1], chk, line);
    *text = t;
    if (nv_exc) return;
    int *pchars;
    long *pboff;
    long plen;
    nv_re_text(pat, &pchars, &pboff, &plen);
    nv_re_compile_pattern(prog, pchars, plen, chk, line);
}
NvVal nv_bi_re_match(int argc, NvVal *args, const char *chk, int line) {
    NvReProg prog;
    NvStr *text;
    nv_re_need("re_match", args, argc, &prog, &text, chk, line);
    if (nv_exc) return nv_nil();
    int *cp;
    long *boff, tlen;
    nv_re_text(text, &cp, &boff, &tlen);
    long *slots = (long *)nv_alloc(sizeof(long) * (size_t)(2 * (prog.ngroups + 1)));
    long s, e;
    int r = nv_re_search(&prog, cp, tlen, 0, &s, &e, slots);
    if (r < 0) { nv_errorf(chk, line, "re: pattern step limit exceeded"); return nv_nil(); }
    return nv_bool(r > 0);
}
NvVal nv_bi_re_find(int argc, NvVal *args, const char *chk, int line) {
    NvReProg prog;
    NvStr *text;
    nv_re_need("re_find", args, argc, &prog, &text, chk, line);
    if (nv_exc) return nv_nil();
    int *cp;
    long *boff, tlen;
    nv_re_text(text, &cp, &boff, &tlen);
    long *slots = (long *)nv_alloc(sizeof(long) * (size_t)(2 * (prog.ngroups + 1)));
    long s, e;
    int r = nv_re_search(&prog, cp, tlen, 0, &s, &e, slots);
    if (r < 0) { nv_errorf(chk, line, "re: pattern step limit exceeded"); return nv_nil(); }
    if (r == 0) return nv_nil();
    return nv_val_str(nv_re_slice(text, boff, s, e));
}
NvVal nv_bi_re_find_all(int argc, NvVal *args, const char *chk, int line) {
    NvReProg prog;
    NvStr *text;
    nv_re_need("re_find_all", args, argc, &prog, &text, chk, line);
    if (nv_exc) return nv_nil();
    int *cp;
    long *boff, tlen;
    nv_re_text(text, &cp, &boff, &tlen);
    long *slots = (long *)nv_alloc(sizeof(long) * (size_t)(2 * (prog.ngroups + 1)));
    NvArr *out = nv_arr_new(4);
    long from = 0;
    while (from <= tlen) {
        long s, e;
        int r = nv_re_search(&prog, cp, tlen, from, &s, &e, slots);
        if (r < 0) { nv_errorf(chk, line, "re: pattern step limit exceeded"); return nv_nil(); }
        if (r == 0) break;
        nv_arr_push(out, nv_val_str(nv_re_slice(text, boff, s, e)));
        from = e > s ? e : s + 1;
    }
    return nv_val_arr(out);
}
void nv_re_expand(NvBuf *out, NvStr *rep, NvStr *text, long *boff, long *slots, long nslots) {
    long i = 0;
    while (i < rep->len) {
        char c = rep->data[i];
        if (c != '$') { nv_buf_putc(out, c); i++; continue; }
        char nx = i + 1 < rep->len ? rep->data[i + 1] : 0;
        if (nx == '$') { nv_buf_putc(out, '$'); i += 2; continue; }
        if (nx >= '0' && nx <= '9') {
            long g = nx - '0';
            if (2 * g + 1 < nslots && slots[2 * g] >= 0 && slots[2 * g + 1] >= 0) {
                NvStr *piece = nv_re_slice(text, boff, slots[2 * g], slots[2 * g + 1]);
                nv_buf_putn(out, piece->data, piece->len);
            }
            i += 2;
            continue;
        }
        nv_buf_putc(out, '$');
        i++;
    }
}
NvVal nv_bi_re_replace(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("re_replace", argc, 3, chk, line);
    NvStr *pat = nv_bi_need_str("re_replace", args[0], chk, line);
    NvStr *text = nv_bi_need_str("re_replace", args[1], chk, line);
    NvStr *rep = nv_bi_need_str("re_replace", args[2], chk, line);
    if (nv_exc) return nv_nil();
    int *pchars;
    long *pboff, plen;
    nv_re_text(pat, &pchars, &pboff, &plen);
    NvReProg prog;
    nv_re_compile_pattern(&prog, pchars, plen, chk, line);
    if (nv_exc) return nv_nil();
    int *cp;
    long *boff, tlen;
    nv_re_text(text, &cp, &boff, &tlen);
    long *slots = (long *)nv_alloc(sizeof(long) * (size_t)(2 * (prog.ngroups + 1)));
    long nslots = 2 * (prog.ngroups + 1);
    NvBuf out;
    nv_buf_init(&out);
    long from = 0;
    while (from <= tlen) {
        long s, e;
        int r = nv_re_search(&prog, cp, tlen, from, &s, &e, slots);
        if (r < 0) { nv_errorf(chk, line, "re: pattern step limit exceeded"); return nv_nil(); }
        if (r == 0) break;
        {
            NvStr *pre = nv_re_slice(text, boff, from, s);
            nv_buf_putn(&out, pre->data, pre->len);
        }
        nv_re_expand(&out, rep, text, boff, slots, nslots);
        if (e > s) {
            from = e;
        } else {
            if (s < tlen) {
                long nb;
                int cpv = nv_utf8_decode((const unsigned char *)text->data, text->len, boff[s], &nb);
                char tmp[4];
                long k = nv_utf8_encode(cpv, tmp);
                nv_buf_putn(&out, tmp, k);
            }
            from = s + 1;
        }
    }
    if (from <= tlen) {
        NvStr *tail = nv_re_slice(text, boff, from, tlen);
        nv_buf_putn(&out, tail->data, tail->len);
    }
    return nv_val_str(nv_buf_finish(&out));
}
NvVal nv_bi_re_split(int argc, NvVal *args, const char *chk, int line) {
    NvReProg prog;
    NvStr *text;
    nv_re_need("re_split", args, argc, &prog, &text, chk, line);
    if (nv_exc) return nv_nil();
    int *cp;
    long *boff, tlen;
    nv_re_text(text, &cp, &boff, &tlen);
    long *slots = (long *)nv_alloc(sizeof(long) * (size_t)(2 * (prog.ngroups + 1)));
    NvArr *out = nv_arr_new(4);
    long from = 0;
    while (from <= tlen) {
        long s, e;
        int r = nv_re_search(&prog, cp, tlen, from, &s, &e, slots);
        if (r < 0) { nv_errorf(chk, line, "re: pattern step limit exceeded"); return nv_nil(); }
        if (r == 0) break;
        nv_arr_push(out, nv_val_str(nv_re_slice(text, boff, from, s)));
        from = e > s ? e : s + 1;
    }
    if (from <= tlen) nv_arr_push(out, nv_val_str(nv_re_slice(text, boff, from, tlen)));
    return nv_val_arr(out);
}
NvVal nv_bi_re_groups(int argc, NvVal *args, const char *chk, int line) {
    NvReProg prog;
    NvStr *text;
    nv_re_need("re_groups", args, argc, &prog, &text, chk, line);
    if (nv_exc) return nv_nil();
    int *cp;
    long *boff, tlen;
    nv_re_text(text, &cp, &boff, &tlen);
    long *slots = (long *)nv_alloc(sizeof(long) * (size_t)(2 * (prog.ngroups + 1)));
    long s, e;
    int r = nv_re_search(&prog, cp, tlen, 0, &s, &e, slots);
    if (r < 0) { nv_errorf(chk, line, "re: pattern step limit exceeded"); return nv_nil(); }
    if (r == 0) return nv_nil();
    NvArr *out = nv_arr_new(4);
    long g = 0;
    while (2 * g + 1 < 2 * (prog.ngroups + 1)) {
        if (slots[2 * g] >= 0 && slots[2 * g + 1] >= 0)
            nv_arr_push(out, nv_val_str(nv_re_slice(text, boff, slots[2 * g], slots[2 * g + 1])));
        else
            nv_arr_push(out, nv_nil());
        g++;
    }
    return nv_val_arr(out);
}

/* ---- path builtins (mirror builtins_path.rs, Windows std::path rules) ---- */
typedef struct {
    char prefix[260]; /* "" | "C:" | "\\\\server\\share" | "\\\\?\\C:" ... */
    int has_root;
    char **segs;
    long nsegs;
} NvPathParts;
int nv_path_sep(char c) { return c == '\\' || c == '/'; }
int nv_path_alpha(char c) { return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z'); }
void nv_path_seg_push(NvPathParts *pp, const char *s, long n) {
    pp->segs = (char **)nv_realloc(pp->segs, sizeof(char *) * (size_t)(pp->nsegs + 1));
    char *seg = (char *)nv_alloc((size_t)n + 1);
    memcpy(seg, s, (size_t)n);
    seg[n] = '\0';
    pp->segs[pp->nsegs++] = seg;
}
void nv_path_parts(const char *s, long len, NvPathParts *pp) {
    pp->prefix[0] = '\0';
    pp->has_root = 0;
    pp->segs = NULL;
    pp->nsegs = 0;
    long i = 0;
    if (len >= 2 && nv_path_sep(s[0]) && nv_path_sep(s[1]) && i + 2 < len && !nv_path_sep(s[2])) {
        /* UNC / verbatim / device prefix: consume the leading components */
        long p = 0;
        p += snprintf(pp->prefix + p, sizeof pp->prefix - (size_t)p, "\\\\");
        i = 2;
        long start = i;
        while (i < len && !nv_path_sep(s[i])) i++;
        long c1n = i - start;
        int special = (c1n == 1 && (s[start] == '?' || s[start] == '.'));
        if (i < len) i++;
        p += snprintf(pp->prefix + p, sizeof pp->prefix - (size_t)p, "%.*s", (int)c1n, s + start);
        long st2 = i;
        while (i < len && !nv_path_sep(s[i])) i++;
        long c2n = i - st2;
        if (i < len) i++;
        if (c2n > 0) p += snprintf(pp->prefix + p, sizeof pp->prefix - (size_t)p, "\\%.*s", (int)c2n, s + st2);
        int unc = special && c2n == 3 && memcmp(s + st2, "UNC", 3) == 0;
        int more = (special && unc) ? 2 : 0;
        for (int k = 0; k < more; k++) {
            long st3 = i;
            while (i < len && !nv_path_sep(s[i])) i++;
            if (i > st3) p += snprintf(pp->prefix + p, sizeof pp->prefix - (size_t)p, "\\%.*s", (int)(i - st3), s + st3);
            if (i < len) i++;
        }
        /* normalize separators in the prefix */
        for (char *q = pp->prefix; *q; q++) if (*q == '/') *q = '\\';
        pp->has_root = 1; /* a UNC/verbatim prefix includes its root */
    } else if (len >= 2 && nv_path_alpha(s[0]) && s[1] == ':') {
        pp->prefix[0] = s[0];
        pp->prefix[1] = ':';
        pp->prefix[2] = '\0';
        i = 2;
    }
    if (i < len && nv_path_sep(s[i])) {
        pp->has_root = 1;
        i++;
    }
    while (i < len) {
        while (i < len && nv_path_sep(s[i])) i++;
        if (i >= len) break;
        long start = i;
        while (i < len && !nv_path_sep(s[i])) i++;
        if (i - start == 1 && s[start] == '.') continue; /* CurDir */
        nv_path_seg_push(pp, s + start, i - start);
    }
}
void nv_path_render(NvPathParts *pp, NvBuf *out) {
    nv_buf_puts(out, pp->prefix);
    if (pp->has_root) nv_buf_putc(out, '\\');
    for (long k = 0; k < pp->nsegs; k++) {
        if (k > 0) nv_buf_putc(out, '\\');
        nv_buf_puts(out, pp->segs[k]);
    }
}
NvStr *nv_path_join_raw(const char *a, long alen, const char *b, long blen) {
    NvBuf out;
    nv_buf_init(&out);
    NvPathParts pb;
    nv_path_parts(b, blen, &pb);
    int b_abs = pb.prefix[0] != '\0' && pb.has_root;
    int b_root_only = pb.prefix[0] == '\0' && pb.has_root;
    int b_prefix_only = pb.prefix[0] != '\0' && !pb.has_root && pb.nsegs == 0;
    if (b_abs) {
        nv_buf_putn(&out, b, blen);
    } else if (b_root_only) {
        NvPathParts pa;
        nv_path_parts(a, alen, &pa);
        nv_buf_puts(&out, pa.prefix);
        nv_buf_putn(&out, b, blen);
    } else if (b_prefix_only) {
        nv_buf_putn(&out, b, blen);
    } else {
        if (alen == 0) {
            nv_buf_putn(&out, b, blen);
        } else {
            nv_buf_putn(&out, a, alen);
            NvPathParts pja;
            nv_path_parts(a, alen, &pja);
            int drive_only = pja.prefix[0] != '\0' && !pja.has_root && pja.nsegs == 0;
            if (!nv_path_sep(a[alen - 1]) && !drive_only) nv_buf_putc(&out, '\\');
            nv_buf_putn(&out, b, blen);
        }
    }
    long n = out.len;
    for (long k = 0; k < n; k++) if (out.data[k] == '/') out.data[k] = '\\';
    return nv_buf_finish(&out);
}
NvVal nv_bi_path_join(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("path_join", argc, 2, chk, line);
    NvStr *a = nv_bi_need_str("path_join", args[0], chk, line);
    NvStr *b = nv_bi_need_str("path_join", args[1], chk, line);
    if (nv_exc) return nv_nil();
    if (a->len == 0) return nv_val_str(nv_str_new(b->data, b->len));
    if (b->len == 0) return nv_val_str(nv_str_new(a->data, a->len));
    return nv_val_str(nv_path_join_raw(a->data, a->len, b->data, b->len));
}
NvVal nv_bi_basename(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("basename", argc, 1, chk, line);
    NvStr *p = nv_bi_need_str("basename", args[0], chk, line);
    if (nv_exc) return nv_nil();
    NvPathParts pp;
    nv_path_parts(p->data, p->len, &pp);
    if (pp.nsegs == 0) return nv_str_from_cstr("");
    const char *last = pp.segs[pp.nsegs - 1];
    if (strcmp(last, "..") == 0) return nv_str_from_cstr("");
    return nv_str_from_cstr(last);
}
NvVal nv_bi_dirname(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("dirname", argc, 1, chk, line);
    NvStr *p = nv_bi_need_str("dirname", args[0], chk, line);
    if (nv_exc) return nv_nil();
    if (p->len == 0) return nv_str_from_cstr(".");
    NvPathParts pp;
    nv_path_parts(p->data, p->len, &pp);
    if (pp.nsegs == 0) {
        /* parent is None: keep the original path (separators normalized) */
        NvBuf out;
        nv_buf_init(&out);
        for (long k = 0; k < p->len; k++)
            nv_buf_putc(&out, nv_path_sep(p->data[k]) ? '\\' : p->data[k]);
        return nv_val_str(nv_buf_finish(&out));
    }
    long end = p->len;
    while (end > 0 && nv_path_sep(p->data[end - 1])) end--;
    long cut = end;
    while (cut > 0 && !nv_path_sep(p->data[cut - 1])) cut--;
    /* keep at least prefix + root when trimming */
    long floor = pp.has_root ? (long)strlen(pp.prefix) + 1 : (long)strlen(pp.prefix);
    long res = cut;
    while (res > floor && nv_path_sep(p->data[res - 1])) res--;
    /* std::path::Components::as_path drops trailing `.` components */
    for (;;) {
        long c2 = res;
        while (c2 > floor && !nv_path_sep(p->data[c2 - 1])) c2--;
        if (res - c2 == 1 && p->data[c2] == '.') {
            res = c2;
            while (res > floor && nv_path_sep(p->data[res - 1])) res--;
        } else {
            break;
        }
    }
    if (res == 0) return nv_str_from_cstr(".");
    NvBuf out;
    nv_buf_init(&out);
    for (long k = 0; k < res; k++)
        nv_buf_putc(&out, nv_path_sep(p->data[k]) ? '\\' : p->data[k]);
    return nv_val_str(nv_buf_finish(&out));
}
NvVal nv_bi_extension(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("extension", argc, 1, chk, line);
    NvStr *p = nv_bi_need_str("extension", args[0], chk, line);
    if (nv_exc) return nv_nil();
    NvPathParts pp;
    nv_path_parts(p->data, p->len, &pp);
    if (pp.nsegs == 0) return nv_nil();
    const char *name = pp.segs[pp.nsegs - 1];
    if (strcmp(name, "..") == 0) return nv_nil();
    long n = (long)strlen(name);
    long k = n - 1;
    while (k >= 0 && name[k] != '.') k--;
    if (k <= 0) return nv_nil(); /* no dot, or dotfile */
    return nv_str_from_cstr(name + k + 1);
}
NvStr *nv_path_normalize_raw(const char *s, long len) {
    NvPathParts pp;
    nv_path_parts(s, len, &pp);
    NvPathParts out;
    out.prefix[0] = '\0';
    out.has_root = 0;
    out.segs = NULL;
    out.nsegs = 0;
    snprintf(out.prefix, sizeof out.prefix, "%s", pp.prefix);
    out.has_root = pp.has_root;
    for (long k = 0; k < pp.nsegs; k++) {
        const char *seg = pp.segs[k];
        if (strcmp(seg, "..") == 0) {
            if (out.nsegs > 0) {
                out.nsegs--;
            } else if (!out.has_root) {
                nv_path_seg_push(&out, "..", 2);
            }
        } else {
            nv_path_seg_push(&out, seg, (long)strlen(seg));
        }
    }
    NvBuf b;
    nv_buf_init(&b);
    nv_path_render(&out, &b);
    if (b.len == 0) {
        nv_buf_putc(&b, '.');
    }
    return nv_buf_finish(&b);
}
NvVal nv_bi_path_normalize(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("path_normalize", argc, 1, chk, line);
    NvStr *p = nv_bi_need_str("path_normalize", args[0], chk, line);
    if (nv_exc) return nv_nil();
    return nv_val_str(nv_path_normalize_raw(p->data, p->len));
}
NvVal nv_bi_path_absolute(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("path_absolute", argc, 1, chk, line);
    NvStr *p = nv_bi_need_str("path_absolute", args[0], chk, line);
    if (nv_exc) return nv_nil();
    char cwdbuf[4096];
    if (!getcwd(cwdbuf, sizeof cwdbuf)) {
        nv_errorf(chk, line, "path_absolute: cannot read current directory: %s (os error %d)", strerror(errno), errno);
        return nv_nil();
    }
    long cl = (long)strlen(cwdbuf);
    NvStr *joined = nv_path_join_raw(cwdbuf, cl, p->data, p->len);
    return nv_val_str(nv_path_normalize_raw(joined->data, joined->len));
}

/* ---- time builtins (mirror builtins_time.rs, UTC proleptic Gregorian) ---- */
long long nv_time_floor_div(long long a, long long b) {
    long long q = a / b;
    if ((a % b != 0) && ((a < 0) != (b < 0))) q--;
    return q;
}
long long nv_time_floor_mod(long long a, long long b) {
    long long r = a % b;
    if (r != 0 && ((r < 0) != (b < 0))) r += b;
    return r;
}
long long nv_time_days_from_civil(long long year, long long month, long long day) {
    long long y = month <= 2 ? year - 1 : year;
    long long era = (y >= 0 ? y : y - 399) / 400;
    long long yoe = y - era * 400;
    long long mp = month > 2 ? month - 3 : month + 9;
    long long doy = (153 * mp + 2) / 5 + day - 1;
    long long doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    return era * 146097 + doe - 719468;
}
void nv_time_civil_from_days(long long days, long long *y_out, long long *m_out, long long *d_out) {
    long long z = days + 719468;
    long long era = (z >= 0 ? z : z - 146096) / 146097;
    long long doe = z - era * 146097;
    long long yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    long long y = yoe + era * 400;
    long long doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    long long mp = (5 * doy + 2) / 153;
    long long d = doy - (153 * mp + 2) / 5 + 1;
    long long m = mp < 10 ? mp + 3 : mp - 9;
    *y_out = m <= 2 ? y + 1 : y;
    *m_out = m;
    *d_out = d;
}
int nv_time_is_leap(long long year) {
    return nv_time_floor_mod(year, 4) == 0 &&
           (nv_time_floor_mod(year, 100) != 0 || nv_time_floor_mod(year, 400) == 0);
}
long long nv_time_days_in_month(long long year, long long month) {
    switch (month) {
        case 1: case 3: case 5: case 7: case 8: case 10: case 12: return 31;
        case 4: case 6: case 9: case 11: return 30;
        case 2: return nv_time_is_leap(year) ? 29 : 28;
        default: return 0;
    }
}
typedef struct {
    long long year, month, day, hour, min, sec, weekday, doy;
} NvTimeParts;
void nv_time_parts_of(long long unix_secs, NvTimeParts *p) {
    long long days = nv_time_floor_div(unix_secs, 86400);
    long long sod = nv_time_floor_mod(unix_secs, 86400);
    nv_time_civil_from_days(days, &p->year, &p->month, &p->day);
    p->hour = sod / 3600;
    p->min = (sod % 3600) / 60;
    p->sec = sod % 60;
    p->weekday = nv_time_floor_mod(days + 4, 7);
    p->doy = days - nv_time_days_from_civil(p->year, 1, 1) + 1;
}
NvVal nv_bi_now_ms(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("now_ms", argc, 0, chk, line);
    (void)args;
#ifdef _WIN32
    struct _timeb tb;
    _ftime(&tb);
    return nv_int((long long)tb.time * 1000LL + (long long)tb.millitm);
#else
    struct timeval tv;
    gettimeofday(&tv, NULL);
    return nv_int((long long)tv.tv_sec * 1000LL + (long long)(tv.tv_usec / 1000));
#endif
}
NvVal nv_bi_date_parts(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("date_parts", argc, 1, chk, line);
    long long secs = nv_bi_need_int("date_parts", args[0], chk, line);
    if (nv_exc) return nv_nil();
    NvTimeParts p;
    nv_time_parts_of(secs, &p);
    NvMap *m = nv_map_alloc();
    const char *keys[8] = {"year", "month", "day", "hour", "min", "sec", "weekday", "doy"};
    long long vals[8] = {p.year, p.month, p.day, p.hour, p.min, p.sec, p.weekday, p.doy};
    for (int k = 0; k < 8; k++) nv_map_set(m, nv_str_from_cstr(keys[k]), nv_int(vals[k]));
    return nv_val_map(m);
}
NvVal nv_bi_time_format(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("time_format", argc, 2, chk, line);
    long long secs = nv_bi_need_int("time_format", args[0], chk, line);
    NvStr *fmt = nv_bi_need_str("time_format", args[1], chk, line);
    if (nv_exc) return nv_nil();
    NvTimeParts p;
    nv_time_parts_of(secs, &p);
    NvBuf out;
    nv_buf_init(&out);
    char tmp[64];
    for (long i = 0; i < fmt->len; i++) {
        char c = fmt->data[i];
        if (c != '%') { nv_buf_putc(&out, c); continue; }
        if (i + 1 >= fmt->len) { nv_buf_putc(&out, '%'); break; }
        char f = fmt->data[++i];
        switch (f) {
            case 'Y': snprintf(tmp, sizeof tmp, "%04lld", p.year); nv_buf_puts(&out, tmp); break;
            case 'm': snprintf(tmp, sizeof tmp, "%02lld", p.month); nv_buf_puts(&out, tmp); break;
            case 'd': snprintf(tmp, sizeof tmp, "%02lld", p.day); nv_buf_puts(&out, tmp); break;
            case 'H': snprintf(tmp, sizeof tmp, "%02lld", p.hour); nv_buf_puts(&out, tmp); break;
            case 'M': snprintf(tmp, sizeof tmp, "%02lld", p.min); nv_buf_puts(&out, tmp); break;
            case 'S': snprintf(tmp, sizeof tmp, "%02lld", p.sec); nv_buf_puts(&out, tmp); break;
            case 'j': snprintf(tmp, sizeof tmp, "%03lld", p.doy); nv_buf_puts(&out, tmp); break;
            case 'w': snprintf(tmp, sizeof tmp, "%lld", p.weekday); nv_buf_puts(&out, tmp); break;
            case '%': nv_buf_putc(&out, '%'); break;
            default:
                nv_buf_putc(&out, '%');
                nv_buf_putc(&out, f);
        }
    }
    return nv_val_str(nv_buf_finish(&out));
}
NvVal nv_bi_days_in_month(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("days_in_month", argc, 2, chk, line);
    long long year = nv_bi_need_int("days_in_month", args[0], chk, line);
    long long month = nv_bi_need_int("days_in_month", args[1], chk, line);
    if (nv_exc) return nv_nil();
    if (month < 1 || month > 12) {
        nv_errorf(chk, line, "days_in_month: month must be 1..12, got %lld", month);
        return nv_nil();
    }
    return nv_int(nv_time_days_in_month(year, month));
}
NvVal nv_bi_is_leap(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("is_leap", argc, 1, chk, line);
    long long year = nv_bi_need_int("is_leap", args[0], chk, line);
    if (nv_exc) return nv_nil();
    return nv_bool(nv_time_is_leap(year));
}

/* ---- system builtins (mirror builtins_system.rs) ---- */
#ifdef _WIN32
__declspec(dllimport) void __stdcall Sleep(unsigned long);
__declspec(dllimport) unsigned long __stdcall GetModuleFileNameA(void *mod, char *buf, unsigned long n);
#endif
const char *nv_sys_env_first(const char **keys, int n) {
    for (int i = 0; i < n; i++) {
        const char *v = getenv(keys[i]);
        if (v && v[0] != '\0') return v;
    }
    return NULL;
}
NvVal nv_bi_platform(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("platform", argc, 0, chk, line);
    (void)args;
#if defined(_WIN32)
    return nv_str_from_cstr("windows");
#elif defined(__linux__)
    return nv_str_from_cstr("linux");
#elif defined(__APPLE__)
    return nv_str_from_cstr("macos");
#else
    return nv_str_from_cstr("other");
#endif
}
NvVal nv_bi_arch(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("arch", argc, 0, chk, line);
    (void)args;
#if defined(__x86_64__) || defined(_M_X64)
    return nv_str_from_cstr("x86_64");
#elif defined(__aarch64__)
    return nv_str_from_cstr("aarch64");
#elif defined(__i386__) || defined(_M_IX86)
    return nv_str_from_cstr("x86");
#elif defined(__arm__)
    return nv_str_from_cstr("arm");
#else
    return nv_str_from_cstr("unknown");
#endif
}
NvVal nv_bi_cpu_count(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("cpu_count", argc, 0, chk, line);
    (void)args;
    const char *n = getenv("NUMBER_OF_PROCESSORS");
    long v = n ? strtol(n, NULL, 10) : 0;
    if (v <= 0) v = 1;
    return nv_int(v);
}
NvVal nv_bi_sleep_ms(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("sleep_ms", argc, 1, chk, line);
    long long ms = nv_bi_need_int("sleep_ms", args[0], chk, line);
    if (ms < 0) {
        nv_errorf(chk, line, "sleep_ms: milliseconds must be non-negative, got %lld", ms);
        return nv_nil();
    }
#ifdef _WIN32
    Sleep((unsigned long)ms);
#else
    struct timespec ts;
    ts.tv_sec = (time_t)(ms / 1000);
    ts.tv_nsec = (long)((ms % 1000) * 1000000);
    nanosleep(&ts, NULL);
#endif
    return nv_nil();
}
int nv_sys_str_cmp(const void *a, const void *b) {
    const char *x = *(const char *const *)a;
    const char *y = *(const char *const *)b;
    const unsigned char *p = (const unsigned char *)x, *q = (const unsigned char *)y;
    while (*p && *p == *q) { p++; q++; }
    return (int)*p - (int)*q;
}
NvVal nv_bi_env_all(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("env_all", argc, 0, chk, line);
    (void)args;
    const char **keys = NULL;
    long n = 0;
#ifdef _WIN32
    char **env = _environ;
#else
    extern char **environ;
    char **env = environ;
#endif
    for (char **e = env; e && *e; e++) {
        const char *eq = strchr(*e, '=');
        if (!eq || eq == *e) continue;
        char *key = (char *)nv_alloc((size_t)(eq - *e) + 1);
        memcpy(key, *e, (size_t)(eq - *e));
        key[eq - *e] = '\0';
        keys = (const char **)nv_realloc(keys, sizeof(char *) * (size_t)(n + 1));
        keys[n++] = key;
    }
    qsort(keys, (size_t)n, sizeof(char *), nv_sys_str_cmp);
    NvMap *m = nv_map_alloc();
    for (long i = 0; i < n; i++) {
        const char *v = getenv(keys[i]);
        nv_map_set(m, nv_str_from_cstr(keys[i]), nv_str_from_cstr(v ? v : ""));
    }
    return nv_val_map(m);
}
NvVal nv_bi_hostname(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("hostname", argc, 0, chk, line);
    (void)args;
    const char *keys[2] = {"COMPUTERNAME", "HOSTNAME"};
    const char *v = nv_sys_env_first(keys, 2);
    return nv_str_from_cstr(v ? v : "");
}
NvVal nv_bi_username(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("username", argc, 0, chk, line);
    (void)args;
    const char *keys[2] = {"USERNAME", "USER"};
    const char *v = nv_sys_env_first(keys, 2);
    return nv_str_from_cstr(v ? v : "");
}
NvVal nv_bi_home_dir(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("home_dir", argc, 0, chk, line);
    (void)args;
#ifdef _WIN32
    const char *keys1[1] = {"USERPROFILE"};
    const char *home = nv_sys_env_first(keys1, 1);
    if (!home) {
        const char *drive = getenv("HOMEDRIVE");
        const char *path = getenv("HOMEPATH");
        if (drive || path) {
            NvBuf b;
            nv_buf_init(&b);
            if (drive) nv_buf_puts(&b, drive);
            if (path) nv_buf_puts(&b, path);
            if (b.len > 0) return nv_val_str(nv_buf_finish(&b));
        }
    }
    if (!home) {
        const char *k[1] = {"HOME"};
        home = nv_sys_env_first(k, 1);
    }
#else
    const char *k1[1] = {"HOME"};
    const char *home = nv_sys_env_first(k1, 1);
    if (!home) {
        const char *k2[1] = {"USERPROFILE"};
        home = nv_sys_env_first(k2, 1);
    }
#endif
    return nv_str_from_cstr(home ? home : "");
}
NvVal nv_bi_exe_path(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("exe_path", argc, 0, chk, line);
    (void)args;
#ifdef _WIN32
    char buf[4096];
    unsigned long n = GetModuleFileNameA(NULL, buf, (unsigned long)sizeof buf);
    if (n == 0) {
        nv_errorf(chk, line, "exe_path: %s (os error %d)", strerror(errno), errno);
        return nv_nil();
    }
    return nv_str_lit(buf, (long)n);
#else
    char buf[4096];
    ssize_t n = readlink("/proc/self/exe", buf, sizeof buf - 1);
    if (n < 0) {
        nv_errorf(chk, line, "exe_path: %s (os error %d)", strerror(errno), errno);
        return nv_nil();
    }
    return nv_str_lit(buf, (long)n);
#endif
}
NvVal nv_bi_pid(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("pid", argc, 0, chk, line);
    (void)args;
#ifdef _WIN32
    return nv_int((long long)_getpid());
#else
    return nv_int((long long)getpid());
#endif
}

/* ---- bits builtins (mirror builtins_bits.rs) ---- */
long nv_bits_index(const char *name, long long n, const char *chk, int line) {
    if (n < 0 || n > 63) {
        nv_errorf(chk, line, "%s: bit index out of range (expected 0..63, got %lld)", name, n);
        return 0;
    }
    return (long)n;
}
NvVal nv_bi_popcount(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("popcount", argc, 1, chk, line);
    long long x = nv_bi_need_int("popcount", args[0], chk, line);
    if (nv_exc) return nv_nil();
    unsigned long long u = (unsigned long long)x;
    long long c = 0;
    while (u) { c += (long long)(u & 1ULL); u >>= 1; }
    return nv_int(c);
}
NvVal nv_bi_clz(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("clz", argc, 1, chk, line);
    long long x = nv_bi_need_int("clz", args[0], chk, line);
    if (nv_exc) return nv_nil();
    unsigned long long u = (unsigned long long)x;
    long long c = 64;
    for (int b = 63; b >= 0; b--) {
        if (u & (1ULL << b)) { c = 63 - b; break; }
    }
    return nv_int(c);
}
NvVal nv_bi_ctz(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("ctz", argc, 1, chk, line);
    long long x = nv_bi_need_int("ctz", args[0], chk, line);
    if (nv_exc) return nv_nil();
    unsigned long long u = (unsigned long long)x;
    long long c = 64;
    for (int b = 0; b < 64; b++) {
        if (u & (1ULL << b)) { c = b; break; }
    }
    return nv_int(c);
}
NvVal nv_bi_bit_length(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("bit_length", argc, 1, chk, line);
    long long x = nv_bi_need_int("bit_length", args[0], chk, line);
    if (nv_exc) return nv_nil();
    unsigned long long u = x < 0 ? 0ULL - (unsigned long long)x : (unsigned long long)x;
    long long c = 0;
    while (u) { c++; u >>= 1; }
    return nv_int(c);
}
NvVal nv_bi_rotl(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("rotl", argc, 2, chk, line);
    long long x = nv_bi_need_int("rotl", args[0], chk, line);
    long long n = nv_bi_need_int("rotl", args[1], chk, line);
    if (nv_exc) return nv_nil();
    unsigned k = (unsigned)(((n % 64) + 64) % 64);
    unsigned long long u = (unsigned long long)x;
    unsigned long long r = k == 0 ? u : ((u << k) | (u >> (64 - k)));
    return nv_int((long long)r);
}
NvVal nv_bi_rotr(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("rotr", argc, 2, chk, line);
    long long x = nv_bi_need_int("rotr", args[0], chk, line);
    long long n = nv_bi_need_int("rotr", args[1], chk, line);
    if (nv_exc) return nv_nil();
    unsigned k = (unsigned)(((n % 64) + 64) % 64);
    unsigned long long u = (unsigned long long)x;
    unsigned long long r = k == 0 ? u : ((u >> k) | (u << (64 - k)));
    return nv_int((long long)r);
}
NvVal nv_bi_bit_get(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("bit_get", argc, 2, chk, line);
    long long x = nv_bi_need_int("bit_get", args[0], chk, line);
    long long n = nv_bi_need_int("bit_get", args[1], chk, line);
    if (nv_exc) return nv_nil();
    long idx = nv_bits_index("bit_get", n, chk, line);
    if (nv_exc) return nv_nil();
    return nv_bool((((unsigned long long)x) >> idx) & 1ULL);
}
NvVal nv_bi_bit_set(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("bit_set", argc, 3, chk, line);
    long long x = nv_bi_need_int("bit_set", args[0], chk, line);
    long long n = nv_bi_need_int("bit_set", args[1], chk, line);
    if (args[2].tag != NV_BOOL) {
        nv_errorf(chk, line, "bit_set expects a bool, got %s", nv_type_name(args[2]));
        return nv_nil();
    }
    int on = args[2].u.b;
    if (nv_exc) return nv_nil();
    long idx = nv_bits_index("bit_set", n, chk, line);
    if (nv_exc) return nv_nil();
    unsigned long long mask = 1ULL << idx;
    unsigned long long out = on ? (((unsigned long long)x) | mask) : (((unsigned long long)x) & ~mask);
    return nv_int((long long)out);
}
NvVal nv_bi_bit_clear(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("bit_clear", argc, 2, chk, line);
    long long x = nv_bi_need_int("bit_clear", args[0], chk, line);
    long long n = nv_bi_need_int("bit_clear", args[1], chk, line);
    if (nv_exc) return nv_nil();
    long idx = nv_bits_index("bit_clear", n, chk, line);
    if (nv_exc) return nv_nil();
    return nv_int((long long)(((unsigned long long)x) & ~(1ULL << idx)));
}
NvVal nv_bi_swap_bytes(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("swap_bytes", argc, 1, chk, line);
    long long x = nv_bi_need_int("swap_bytes", args[0], chk, line);
    if (nv_exc) return nv_nil();
    unsigned long long u = (unsigned long long)x;
    unsigned long long r = 0;
    for (int k = 0; k < 8; k++) r |= ((u >> (8 * k)) & 0xFFULL) << (8 * (7 - k));
    return nv_int((long long)r);
}
NvVal nv_bi_reverse_bits(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("reverse_bits", argc, 1, chk, line);
    long long x = nv_bi_need_int("reverse_bits", args[0], chk, line);
    if (nv_exc) return nv_nil();
    unsigned long long u = (unsigned long long)x;
    unsigned long long r = 0;
    for (int k = 0; k < 64; k++) { r = (r << 1) | (u & 1ULL); u >>= 1; }
    return nv_int((long long)r);
}

/* ---- net builtins (mirror builtins_net.rs) ---- */
#ifdef _WIN32
typedef unsigned long long NvSock;
#define NV_INVALID_SOCK ((NvSock)(~0ULL))
typedef struct {
    int (__stdcall *WSAStartup)(unsigned short, void *);
    NvSock (__stdcall *ws_socket)(int, int, int);
    int (__stdcall *ws_connect)(NvSock, const void *, int);
    int (__stdcall *ws_send)(NvSock, const char *, int, int);
    int (__stdcall *ws_recv)(NvSock, char *, int, int);
    int (__stdcall *ws_closesocket)(NvSock);
    int (__stdcall *ws_shutdown)(NvSock, int);
    int (__stdcall *ws_setsockopt)(NvSock, int, int, const char *, int);
    int (__stdcall *ws_getaddrinfo)(const char *, const char *, const void *, void *);
    void (__stdcall *ws_freeaddrinfo)(void *);
    const char *(__stdcall *ws_inet_ntop)(int, const void *, char *, unsigned long);
    int (__stdcall *ws_getsockname)(NvSock, void *, int *);
    int (__stdcall *ws_WSAGetLastError)(void);
} NvWinsock;
static NvWinsock nv_ws;
static int nv_ws_ready = 0;
__declspec(dllimport) void *__stdcall LoadLibraryA(const char *name);
__declspec(dllimport) void *__stdcall GetProcAddress(void *mod, const char *name);
void nv_net_init(void) {
    if (nv_ws_ready) return;
    void *lib = LoadLibraryA("ws2_32.dll");
    if (!lib) nv_die("cannot load ws2_32.dll");
    nv_ws.WSAStartup = (int (__stdcall *)(unsigned short, void *))GetProcAddress(lib, "WSAStartup");
    nv_ws.ws_socket = (NvSock (__stdcall *)(int, int, int))GetProcAddress(lib, "socket");
    nv_ws.ws_connect = (int (__stdcall *)(NvSock, const void *, int))GetProcAddress(lib, "connect");
    nv_ws.ws_send = (int (__stdcall *)(NvSock, const char *, int, int))GetProcAddress(lib, "send");
    nv_ws.ws_recv = (int (__stdcall *)(NvSock, char *, int, int))GetProcAddress(lib, "recv");
    nv_ws.ws_closesocket = (int (__stdcall *)(NvSock))GetProcAddress(lib, "closesocket");
    nv_ws.ws_shutdown = (int (__stdcall *)(NvSock, int))GetProcAddress(lib, "shutdown");
    nv_ws.ws_setsockopt = (int (__stdcall *)(NvSock, int, int, const char *, int))GetProcAddress(lib, "setsockopt");
    nv_ws.ws_getaddrinfo = (int (__stdcall *)(const char *, const char *, const void *, void *))GetProcAddress(lib, "getaddrinfo");
    nv_ws.ws_freeaddrinfo = (void (__stdcall *)(void *))GetProcAddress(lib, "freeaddrinfo");
    nv_ws.ws_inet_ntop = (const char *(__stdcall *)(int, const void *, char *, unsigned long))GetProcAddress(lib, "inet_ntop");
    nv_ws.ws_getsockname = (int (__stdcall *)(NvSock, void *, int *))GetProcAddress(lib, "getsockname");
    nv_ws.ws_WSAGetLastError = (int (__stdcall *)(void))GetProcAddress(lib, "WSAGetLastError");
    {
        union { unsigned long long align; unsigned char bytes[1024]; } wsa;
        memset(&wsa, 0, sizeof wsa);
        nv_ws.WSAStartup(0x0202, wsa.bytes);
    }
    nv_ws_ready = 1;
}
typedef struct NvAddrInfo {
    int ai_flags;
    int ai_family;
    int ai_socktype;
    int ai_protocol;
    size_t ai_addrlen;
    char *ai_canonname;
    void *ai_addr;
    struct NvAddrInfo *ai_next;
} NvAddrInfo;
#define NV_AF_UNSPEC 0
#define NV_AF_INET 2
#define NV_AF_INET6 23
#define NV_SOCK_STREAM 1
#define NV_SOCK_DGRAM 2
#define NV_SOL_SOCKET 0xffff
#define NV_SO_RCVTIMEO 0x1006
#define NV_SO_SNDTIMEO 0x1005
#define NV_IPPROTO_TCP 6
#define NV_TCP_NODELAY 1
#else
typedef int NvSock;
#define NV_INVALID_SOCK (-1)
#define NV_AF_UNSPEC AF_UNSPEC
#define NV_AF_INET AF_INET
#define NV_AF_INET6 AF_INET6
#define NV_SOCK_STREAM SOCK_STREAM
#define NV_SOCK_DGRAM SOCK_DGRAM
#define NV_SOL_SOCKET SOL_SOCKET
#define NV_SO_RCVTIMEO SO_RCVTIMEO
#define NV_SO_SNDTIMEO SO_SNDTIMEO
#define NV_IPPROTO_TCP IPPROTO_TCP
#define NV_TCP_NODELAY TCP_NODELAY
void nv_net_init(void) {}
#endif
NvSock nv_sock_open(int family, int type, int proto) {
#ifdef _WIN32
    return nv_ws.ws_socket(family, type, proto);
#else
    return socket(family, type, proto);
#endif
}
int nv_sock_connect(NvSock s, const void *addr, int alen) {
#ifdef _WIN32
    return nv_ws.ws_connect(s, addr, alen);
#else
    return connect(s, (const struct sockaddr *)addr, (socklen_t)alen);
#endif
}
int nv_sock_send(NvSock s, const char *buf, int n) {
#ifdef _WIN32
    return nv_ws.ws_send(s, buf, n, 0);
#else
    return (int)send(s, buf, (size_t)n, 0);
#endif
}
int nv_sock_recv(NvSock s, char *buf, int n) {
#ifdef _WIN32
    return nv_ws.ws_recv(s, buf, n, 0);
#else
    return (int)recv(s, buf, (size_t)n, 0);
#endif
}
void nv_sock_close(NvSock s) {
#ifdef _WIN32
    nv_ws.ws_closesocket(s);
#else
    close(s);
#endif
}
void nv_sock_shutdown(NvSock s) {
#ifdef _WIN32
    nv_ws.ws_shutdown(s, 2); /* SD_BOTH */
#else
    shutdown(s, SHUT_RDWR);
#endif
}
void nv_sock_set_timeout(NvSock s, long long ms) {
#ifdef _WIN32
    unsigned long v = (unsigned long)ms;
    nv_ws.ws_setsockopt(s, NV_SOL_SOCKET, NV_SO_RCVTIMEO, (const char *)&v, (int)sizeof v);
    nv_ws.ws_setsockopt(s, NV_SOL_SOCKET, NV_SO_SNDTIMEO, (const char *)&v, (int)sizeof v);
#else
    struct timeval tv;
    tv.tv_sec = ms / 1000;
    tv.tv_usec = (ms % 1000) * 1000;
    setsockopt(s, NV_SOL_SOCKET, NV_SO_RCVTIMEO, &tv, sizeof tv);
    setsockopt(s, NV_SOL_SOCKET, NV_SO_SNDTIMEO, &tv, sizeof tv);
#endif
}
int nv_sock_nodelay(NvSock s) {
#ifdef _WIN32
    int one = 1;
    return nv_ws.ws_setsockopt(s, NV_IPPROTO_TCP, NV_TCP_NODELAY, (const char *)&one, (int)sizeof one);
#else
    int one = 1;
    return setsockopt(s, NV_IPPROTO_TCP, NV_TCP_NODELAY, &one, sizeof one);
#endif
}
int nv_addrinfo_resolve(const char *host, const char *port, int socktype, NvAddrInfo **out) {
#ifdef _WIN32
    NvAddrInfo hints;
    memset(&hints, 0, sizeof hints);
    hints.ai_family = NV_AF_UNSPEC;
    hints.ai_socktype = socktype;
    return nv_ws.ws_getaddrinfo(host, port, &hints, (void **)out);
#else
    struct addrinfo hints;
    memset(&hints, 0, sizeof hints);
    hints.ai_family = NV_AF_UNSPEC;
    hints.ai_socktype = socktype;
    return getaddrinfo(host, port, &hints, (struct addrinfo **)out);
#endif
}
void nv_addrinfo_free(NvAddrInfo *ai) {
#ifdef _WIN32
    nv_ws.ws_freeaddrinfo(ai);
#else
    freeaddrinfo((struct addrinfo *)ai);
#endif
}
/* Numeric IP text of a sockaddr ("" when unknown). */
void nv_sockaddr_ip(NvAddrInfo *ai, char *buf, int buflen) {
    buf[0] = '\0';
    if (!ai->ai_addr) return;
    int family = *(int *)ai->ai_addr; /* sa_family is the first field on Windows */
#ifdef _WIN32
    unsigned short fam = *(unsigned short *)ai->ai_addr;
    if (fam == NV_AF_INET) {
        unsigned char *addr = (unsigned char *)ai->ai_addr + 4;
        nv_ws.ws_inet_ntop(NV_AF_INET, addr, buf, (unsigned long)buflen);
    } else if (fam == NV_AF_INET6) {
        unsigned char *addr = (unsigned char *)ai->ai_addr + 8;
        nv_ws.ws_inet_ntop(NV_AF_INET6, addr, buf, (unsigned long)buflen);
    }
#else
    struct sockaddr *sa = (struct sockaddr *)ai->ai_addr;
    if (sa->sa_family == AF_INET) {
        inet_ntop(AF_INET, &((struct sockaddr_in *)sa)->sin_addr, buf, (socklen_t)buflen);
    } else if (sa->sa_family == AF_INET6) {
        inet_ntop(AF_INET6, &((struct sockaddr_in6 *)sa)->sin6_addr, buf, (socklen_t)buflen);
    }
#endif
    (void)family;
}
/* Handle table (monotonic ids, never reused). */
typedef struct { long long id; NvSock sock; } NvNetHandle;
NvNetHandle *nv_net_handles = NULL;
long nv_net_count = 0;
long long nv_net_next = 1;
NvNetHandle *nv_net_find(long long id) {
    for (long i = 0; i < nv_net_count; i++)
        if (nv_net_handles[i].id == id) return &nv_net_handles[i];
    return NULL;
}
void nv_net_remove(long pos) {
    for (long i = pos; i + 1 < nv_net_count; i++) nv_net_handles[i] = nv_net_handles[i + 1];
    nv_net_count--;
}
void nv_net_gate(const char *name, const char *chk, int line) {
    nv_caps_ensure();
    if (!nv_caps_net) nv_errorf(chk, line, "%s: net: disabled by NOVA_SANDBOX", name);
}
void nv_net_ioerr(const char *name, int err, const char *chk, int line) {
#ifdef _WIN32
    switch (err) {
        case 10060:
        case 10035:
            nv_errorf(chk, line, "%s: timed out", name);
            return;
        case 10061:
            nv_errorf(chk, line, "%s: No connection could be made because the target machine actively refused it. (os error 10061)", name);
            return;
        case 10054:
            nv_errorf(chk, line, "%s: An existing connection was forcibly closed by the remote host. (os error 10054)", name);
            return;
        default:
            nv_errorf(chk, line, "%s: socket error (os error %d)", name, err);
            return;
    }
#else
    nv_errorf(chk, line, "%s: %s (os error %d)", name, strerror(err), err);
#endif
}
int nv_net_last_error(void) {
#ifdef _WIN32
    return nv_ws.ws_WSAGetLastError();
#else
    return errno;
#endif
}
const char *nv_net_err_msg(int err) {
#ifdef _WIN32
    switch (err) {
        case 10061: return "No connection could be made because the target machine actively refused it.";
        case 10060: return "A connection attempt failed because the connected party did not properly respond after a period of time, or established connection failed because connected host has failed to respond.";
        case 10054: return "An existing connection was forcibly closed by the remote host.";
        case 10049: return "Cannot assign requested address.";
        case 10065: return "No route to host.";
        case 10051: return "A socket operation was attempted to an unreachable network.";
        default: return "socket error";
    }
#else
    return strerror(err);
#endif
}
const char *nv_net_gai_msg(int rc) {
#ifdef _WIN32
    switch (rc) {
        case 11001: return "No such host is known.";
        case 11002: return "A temporary failure occurred, and the local server could not resolve the name.";
        case 11004: return "No address associated with the hostname.";
        default: return "getaddrinfo failed";
    }
#else
    return gai_strerror(rc);
#endif
}
NvSock nv_net_connect_stream(const char *name, const char *host, long port, const char *chk, int line) {
    char portstr[16];
    snprintf(portstr, sizeof portstr, "%ld", port);
    NvAddrInfo *res = NULL;
    int rc = nv_addrinfo_resolve(host, portstr, NV_SOCK_STREAM, &res);
    if (rc != 0) {
        nv_errorf(chk, line, "%s: cannot resolve '%s': %s (os error %d)", name, host, nv_net_gai_msg(rc), rc);
        return NV_INVALID_SOCK;
    }
    NvSock ok = NV_INVALID_SOCK;
    int tried = 0;
    int last_err = 0;
    for (NvAddrInfo *ai = res; ai; ai = ai->ai_next) {
        NvSock s = nv_sock_open(ai->ai_family, ai->ai_socktype, ai->ai_protocol);
        if (s == NV_INVALID_SOCK) continue;
        tried = 1;
        if (nv_sock_connect(s, ai->ai_addr, (int)ai->ai_addrlen) == 0) {
            nv_sock_set_timeout(s, 5000);
            nv_sock_nodelay(s);
            ok = s;
            break;
        }
        last_err = nv_net_last_error();
        nv_sock_close(s);
    }
    nv_addrinfo_free(res);
    if (ok == NV_INVALID_SOCK) {
        if (tried)
            nv_errorf(chk, line, "%s: cannot connect to %s:%ld: %s (os error %d)", name, host, port, nv_net_err_msg(last_err), last_err);
        else
            nv_errorf(chk, line, "%s: cannot resolve '%s': no addresses", name, host);
    }
    return ok;
}
NvVal nv_bi_tcp_connect(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("tcp_connect", argc, 2, chk, line);
    nv_net_gate("tcp_connect", chk, line);
    if (nv_exc) return nv_nil();
    NvStr *host = nv_bi_need_str("tcp_connect", args[0], chk, line);
    long long port = nv_bi_need_int("tcp_connect", args[1], chk, line);
    if (nv_exc) return nv_nil();
    if (port < 0 || port > 65535) {
        nv_errorf(chk, line, "tcp_connect: port out of range: %lld", port);
        return nv_nil();
    }
    nv_net_init();
    NvSock s = nv_net_connect_stream("tcp_connect", host->data, (long)port, chk, line);
    if (nv_exc) return nv_nil();
    nv_net_handles = (NvNetHandle *)nv_realloc(nv_net_handles, sizeof(NvNetHandle) * (size_t)(nv_net_count + 1));
    nv_net_handles[nv_net_count].id = nv_net_next;
    nv_net_handles[nv_net_count].sock = s;
    nv_net_count++;
    return nv_int(nv_net_next++);
}
NvVal nv_bi_tcp_send(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("tcp_send", argc, 2, chk, line);
    nv_net_gate("tcp_send", chk, line);
    if (nv_exc) return nv_nil();
    long long handle = nv_bi_need_int("tcp_send", args[0], chk, line);
    NvStr *data = nv_bi_need_str("tcp_send", args[1], chk, line);
    if (nv_exc) return nv_nil();
    NvNetHandle *h = nv_net_find(handle);
    if (!h) {
        nv_errorf(chk, line, "tcp_send: unknown handle %lld", handle);
        return nv_nil();
    }
    long sent = 0;
    while (sent < data->len) {
        int n = nv_sock_send(h->sock, data->data + sent, (int)(data->len - sent));
        if (n <= 0) {
            nv_net_ioerr("tcp_send", 0, chk, line);
            return nv_nil();
        }
        sent += n;
    }
    return nv_int(data->len);
}
/* Lossy UTF-8 conversion (Rust String::from_utf8_lossy shape). */
void nv_utf8_lossy(NvBuf *out, const char *s, long len) {
    long i = 0;
    while (i < len) {
        unsigned char c = (unsigned char)s[i];
        long n = 0;
        if (c < 0x80) n = 1;
        else if ((c & 0xE0) == 0xC0) n = 2;
        else if ((c & 0xF0) == 0xE0) n = 3;
        else if ((c & 0xF8) == 0xF0) n = 4;
        int valid = n > 0 && i + n <= len;
        if (valid) {
            for (long k = 1; k < n; k++)
                if (((unsigned char)s[i + k] & 0xC0) != 0x80) { valid = 0; break; }
        }
        if (valid && n > 1) {
            long cp = c & (n == 2 ? 0x1F : (n == 3 ? 0x0F : 0x07));
            for (long k = 1; k < n; k++) cp = (cp << 6) | ((unsigned char)s[i + k] & 0x3F);
            if ((n == 2 && cp < 0x80) || (n == 3 && cp < 0x800) || (n == 4 && cp < 0x10000) ||
                (cp >= 0xD800 && cp <= 0xDFFF) || cp > 0x10FFFF) valid = 0;
        }
        if (valid) {
            nv_buf_putn(out, s + i, n);
            i += n;
        } else {
            nv_buf_puts(out, "\xEF\xBF\xBD");
            /* Rust skips the whole invalid sequence prefix */
            if (n > 0 && i + 1 < len) {
                long skip = 1;
                while (skip < n - 1 && i + skip < len && ((unsigned char)s[i + skip] & 0xC0) == 0x80) skip++;
                i += skip;
            } else {
                i += 1;
            }
        }
    }
}
NvVal nv_bi_tcp_recv(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("tcp_recv", argc, 2, chk, line);
    nv_net_gate("tcp_recv", chk, line);
    if (nv_exc) return nv_nil();
    long long handle = nv_bi_need_int("tcp_recv", args[0], chk, line);
    long long max = nv_bi_need_int("tcp_recv", args[1], chk, line);
    if (nv_exc) return nv_nil();
    if (max <= 0) {
        nv_errorf(chk, line, "tcp_recv: max must be positive, got %lld", max);
        return nv_nil();
    }
    if (max > 16777216LL) max = 16777216LL;
    NvNetHandle *h = nv_net_find(handle);
    if (!h) {
        nv_errorf(chk, line, "tcp_recv: unknown handle %lld", handle);
        return nv_nil();
    }
    char *buf = (char *)nv_alloc((size_t)max);
    int n = nv_sock_recv(h->sock, buf, (int)max);
    if (n < 0) {
        nv_net_ioerr("tcp_recv", 0, chk, line);
        return nv_nil();
    }
    if (n == 0) return nv_nil();
    NvBuf out;
    nv_buf_init(&out);
    nv_utf8_lossy(&out, buf, n);
    return nv_val_str(nv_buf_finish(&out));
}
NvVal nv_bi_tcp_close(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("tcp_close", argc, 1, chk, line);
    nv_net_gate("tcp_close", chk, line);
    if (nv_exc) return nv_nil();
    long long handle = nv_bi_need_int("tcp_close", args[0], chk, line);
    if (nv_exc) return nv_nil();
    long pos = -1;
    for (long i = 0; i < nv_net_count; i++) if (nv_net_handles[i].id == handle) { pos = i; break; }
    if (pos < 0) {
        nv_errorf(chk, line, "tcp_close: unknown handle %lld", handle);
        return nv_nil();
    }
    nv_sock_close(nv_net_handles[pos].sock);
    nv_net_remove(pos);
    return nv_nil();
}
NvVal nv_bi_tcp_shutdown(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("tcp_shutdown", argc, 1, chk, line);
    nv_net_gate("tcp_shutdown", chk, line);
    if (nv_exc) return nv_nil();
    long long handle = nv_bi_need_int("tcp_shutdown", args[0], chk, line);
    if (nv_exc) return nv_nil();
    NvNetHandle *h = nv_net_find(handle);
    if (!h) {
        nv_errorf(chk, line, "tcp_shutdown: unknown handle %lld", handle);
        return nv_nil();
    }
    nv_sock_shutdown(h->sock);
    return nv_nil();
}
NvVal nv_bi_set_timeout(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("set_timeout", argc, 2, chk, line);
    nv_net_gate("set_timeout", chk, line);
    if (nv_exc) return nv_nil();
    long long handle = nv_bi_need_int("set_timeout", args[0], chk, line);
    long long ms = nv_bi_need_int("set_timeout", args[1], chk, line);
    if (nv_exc) return nv_nil();
    if (ms < 0) {
        nv_errorf(chk, line, "set_timeout: timeout must be >= 0, got %lld", ms);
        return nv_nil();
    }
    NvNetHandle *h = nv_net_find(handle);
    if (!h) {
        nv_errorf(chk, line, "set_timeout: unknown handle %lld", handle);
        return nv_nil();
    }
    /* Rust None (0) clears the timeout: setsockopt(0) means "block forever". */
    nv_sock_set_timeout(h->sock, ms);
    return nv_nil();
}
NvVal nv_bi_dns_lookup(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("dns_lookup", argc, 1, chk, line);
    nv_net_gate("dns_lookup", chk, line);
    if (nv_exc) return nv_nil();
    NvStr *host = nv_bi_need_str("dns_lookup", args[0], chk, line);
    if (nv_exc) return nv_nil();
    nv_net_init();
    NvAddrInfo *res = NULL;
    int rc = nv_addrinfo_resolve(host->data, NULL, 0, &res);
    if (rc != 0) {
        nv_errorf(chk, line, "dns_lookup: cannot resolve '%s': %s (os error %d)", host->data, nv_net_gai_msg(rc), rc);
        return nv_nil();
    }
    NvArr *out = nv_arr_new(4);
    for (NvAddrInfo *ai = res; ai; ai = ai->ai_next) {
        char ip[128];
        nv_sockaddr_ip(ai, ip, sizeof ip);
        if (ip[0] == '\0') continue;
        int seen = 0;
        for (long k = 0; k < out->len; k++)
            if (strcmp(out->items[k].u.s->data, ip) == 0) { seen = 1; break; }
        if (!seen) nv_arr_push(out, nv_str_from_cstr(ip));
    }
    nv_addrinfo_free(res);
    return nv_val_arr(out);
}
NvVal nv_bi_local_ip(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("local_ip", argc, 0, chk, line);
    nv_net_gate("local_ip", chk, line);
    if (nv_exc) return nv_nil();
    (void)args;
    nv_net_init();
    const char *probes[2] = {"8.8.8.8", "192.0.2.1"};
    for (int pk = 0; pk < 2; pk++) {
        NvSock s = nv_sock_open(NV_AF_INET, NV_SOCK_DGRAM, 0);
        if (s == NV_INVALID_SOCK) continue;
        unsigned char addr[16];
        memset(addr, 0, sizeof addr);
        *(unsigned short *)(addr + 0) = NV_AF_INET;
        *(unsigned short *)(addr + 2) = (unsigned short)(((80u >> 8) | (80u << 8)) & 0xFFFF);
        int a, b, c, d;
        sscanf(probes[pk], "%d.%d.%d.%d", &a, &b, &c, &d);
        addr[4] = (unsigned char)a; addr[5] = (unsigned char)b; addr[6] = (unsigned char)c; addr[7] = (unsigned char)d;
        if (nv_sock_connect(s, addr, 16) == 0) {
            unsigned char local[16];
            int llen = 16;
#ifdef _WIN32
            int rc = nv_ws.ws_getsockname(s, local, &llen);
#else
            socklen_t sl = sizeof(struct sockaddr_in);
            int rc = getsockname(s, (struct sockaddr *)local, &sl);
#endif
            NvSock tmp = s;
            nv_sock_close(tmp);
            if (rc == 0) {
                char ip[64];
#ifdef _WIN32
                nv_ws.ws_inet_ntop(NV_AF_INET, local + 4, ip, sizeof ip);
#else
                inet_ntop(AF_INET, local + 4, ip, sizeof ip);
#endif
                return nv_str_from_cstr(ip);
            }
        } else {
            nv_sock_close(s);
        }
    }
    return nv_nil();
}
/* HTTP/1.1 over the socket, mirroring http_get_impl. */
int nv_http_readline(NvSock s, NvBuf *line) {
    line->len = 0;
    for (;;) {
        char c;
        int n = nv_sock_recv(s, &c, 1);
        if (n < 0) { line->data[line->len] = '\0'; return -1; }
        if (n == 0) { line->data[line->len] = '\0'; return (int)line->len; }
        nv_buf_putc(line, c);
        if (c == '\n') { line->data[line->len] = '\0'; return (int)line->len; }
    }
}
int nv_http_read_exact(NvSock s, char *buf, long n) {
    long got = 0;
    while (got < n) {
        int r = nv_sock_recv(s, buf + got, (int)(n - got));
        if (r <= 0) return -1;
        got += r;
    }
    return 0;
}
NvVal nv_http_get_impl(NvStr *url, const char *chk, int line) {
    /* parse scheme */
    const char *u = url->data;
    long ulen = url->len;
    long sep = nv_find_bytes(u, ulen, "://", 3);
    if (sep < 0) {
        nv_errorf(chk, line, "http_get: invalid url (expected http://host[:port]/path)");
        return nv_nil();
    }
    char scheme[32];
    long sl = sep < 31 ? sep : 31;
    memcpy(scheme, u, (size_t)sl);
    scheme[sl] = '\0';
    int is_https = 1, is_http = 1;
    const char *hs = "https", *hp = "http";
    for (long k = 0; k < sl; k++) {
        char c = scheme[k];
        char lc = (c >= 'A' && c <= 'Z') ? (char)(c + 32) : c;
        if (k < 5 && lc != hs[k]) is_https = 0;
        if (k < 4 && lc != hp[k]) is_http = 0;
    }
    if (sl != 5) is_https = 0;
    if (sl != 4) is_http = 0;
    if (is_https) {
        nv_errorf(chk, line, "http_get: https not supported (no TLS)");
        return nv_nil();
    }
    if (!is_http) {
        nv_errorf(chk, line, "http_get: unsupported scheme '%s'", scheme);
        return nv_nil();
    }
    const char *rest = u + sep + 3;
    long rlen = ulen - sep - 3;
    long aend = rlen;
    for (long k = 0; k < rlen; k++) {
        if (rest[k] == '/' || rest[k] == '?' || rest[k] == '#') { aend = k; break; }
    }
    /* authority = rest[0..aend); raw path = rest[aend..] or "/" */
    char authority[512];
    long al = aend < 511 ? aend : 511;
    memcpy(authority, rest, (size_t)al);
    authority[al] = '\0';
    NvBuf pathbuf;
    nv_buf_init(&pathbuf);
    if (aend == rlen) {
        nv_buf_puts(&pathbuf, "/");
    } else {
        long h = aend;
        while (h < rlen && rest[h] != '#') h++;
        nv_buf_putn(&pathbuf, rest + aend, h - aend);
        if (pathbuf.len == 0 || pathbuf.data[0] != '/') {
            NvBuf tmp;
            nv_buf_init(&tmp);
            nv_buf_putc(&tmp, '/');
            nv_buf_putn(&tmp, pathbuf.data, pathbuf.len);
            pathbuf = tmp;
        }
    }
    /* authority parse: [userinfo@]host[:port] */
    char *auth = authority;
    char *at = strrchr(auth, '@');
    if (at) auth = at + 1;
    if (auth[0] == '\0') {
        nv_errorf(chk, line, "http_get: missing host");
        return nv_nil();
    }
    char host[256];
    long port = 80;
    if (auth[0] == '[') {
        char *end = strchr(auth, ']');
        if (!end) {
            nv_errorf(chk, line, "http_get: invalid IPv6 host");
            return nv_nil();
        }
        long hl = end - auth - 1;
        if (hl > 255) hl = 255;
        memcpy(host, auth + 1, (size_t)hl);
        host[hl] = '\0';
        if (end[1] == ':') {
            port = strtol(end + 2, NULL, 10);
        } else if (end[1] != '\0') {
            nv_errorf(chk, line, "http_get: invalid url authority");
            return nv_nil();
        }
    } else {
        char *colon = strrchr(auth, ':');
        if (colon) {
            long hl = colon - auth;
            if (hl > 255) hl = 255;
            memcpy(host, auth, (size_t)hl);
            host[hl] = '\0';
            const char *ps = colon + 1;
            if (*ps != '\0') {
                char *endp = NULL;
                long v = strtol(ps, &endp, 10);
                if (endp == ps || *endp != '\0' || v < 0 || v > 65535) {
                    nv_errorf(chk, line, "http_get: invalid port '%s'", ps);
                    return nv_nil();
                }
                port = v;
            }
        } else {
            long hl = (long)strlen(auth);
            if (hl > 255) hl = 255;
            memcpy(host, auth, (size_t)hl);
            host[hl] = '\0';
        }
    }
    if (host[0] == '\0') {
        nv_errorf(chk, line, "http_get: missing host");
        return nv_nil();
    }
    NvSock s = nv_net_connect_stream("http_get", host, port, chk, line);
    if (nv_exc) return nv_nil();
    NvBuf req;
    nv_buf_init(&req);
    nv_buf_puts(&req, "GET ");
    nv_buf_putn(&req, pathbuf.data, pathbuf.len);
    nv_buf_puts(&req, " HTTP/1.1\r\nHost: ");
    if (port == 80) nv_buf_puts(&req, host);
    else if (strchr(host, ':')) { nv_buf_putc(&req, '['); nv_buf_puts(&req, host); nv_buf_putc(&req, ']'); nv_buf_putc(&req, ':'); char pb[16]; snprintf(pb, sizeof pb, "%ld", port); nv_buf_puts(&req, pb); }
    else { nv_buf_puts(&req, host); nv_buf_putc(&req, ':'); char pb[16]; snprintf(pb, sizeof pb, "%ld", port); nv_buf_puts(&req, pb); }
    nv_buf_puts(&req, "\r\nUser-Agent: Nova/@NV_VERSION@\r\nAccept: */*\r\nConnection: close\r\n\r\n");
    long sent = 0;
    while (sent < req.len) {
        int n = nv_sock_send(s, req.data + sent, (int)(req.len - sent));
        if (n <= 0) { nv_net_ioerr("http_get", 0, chk, line); nv_sock_close(s); return nv_nil(); }
        sent += n;
    }
    /* status line + headers */
    long status = 0;
    NvBuf headers;
    nv_buf_init(&headers);
    for (;;) {
        NvBuf l;
        nv_buf_init(&l);
        int n = nv_http_readline(s, &l);
        if (n < 0) { nv_net_ioerr("http_get", 0, chk, line); nv_sock_close(s); return nv_nil(); }
        if (n == 0) { nv_errorf(chk, line, "http_get: connection closed before response"); nv_sock_close(s); return nv_nil(); }
        /* parse version and code */
        char ver[16] = "", codebuf[64] = "";
        sscanf(l.data, "%15s %63s", ver, codebuf);
        if (strncmp(ver, "HTTP/", 5) != 0) {
            NvBuf t;
            nv_buf_init(&t);
            long te = l.len;
            while (te > 0 && (l.data[te-1] == '\r' || l.data[te-1] == '\n')) te--;
            nv_buf_putn(&t, l.data, te);
            t.data[t.len] = '\0';
            nv_errorf(chk, line, "http_get: malformed status line '%s'", t.data);
            nv_sock_close(s);
            return nv_nil();
        }
        status = strtol(codebuf, NULL, 10);
        long total = l.len;
        headers.len = 0;
        for (;;) {
            NvBuf hl;
            nv_buf_init(&hl);
            int hn = nv_http_readline(s, &hl);
            if (hn < 0) { nv_net_ioerr("http_get", 0, chk, line); nv_sock_close(s); return nv_nil(); }
            if (hn == 0) { nv_errorf(chk, line, "http_get: connection closed in headers"); nv_sock_close(s); return nv_nil(); }
            total += hn;
            if (total > 65536) { nv_errorf(chk, line, "http_get: response headers too large"); nv_sock_close(s); return nv_nil(); }
            if ((hn == 2 && hl.data[0] == '\r' && hl.data[1] == '\n') || (hn == 1 && hl.data[0] == '\n')) break;
            long he = hl.len;
            while (he > 0 && (hl.data[he-1] == '\r' || hl.data[he-1] == '\n')) he--;
            nv_buf_putn(&headers, hl.data, he);
            nv_buf_putc(&headers, '\n');
        }
        if (status >= 100 && status < 200) continue;
        break;
    }
    if (status < 200 || status > 299) {
        nv_errorf(chk, line, "http_get: HTTP status %ld", status);
        nv_sock_close(s);
        return nv_nil();
    }
    /* header scan: content-length, transfer-encoding */
    long long content_length = -1;
    int have_cl = 0;
    int chunked = 0;
    {
        long start = 0;
        for (long k = 0; k <= headers.len; k++) {
            if (k == headers.len || headers.data[k] == '\n') {
                if (k > start) {
                    char name[128], val[512];
                    long j = start;
                    while (j < k && headers.data[j] != ':') j++;
                    long nl2 = j - start;
                    if (nl2 > 127) nl2 = 127;
                    memcpy(name, headers.data + start, (size_t)nl2);
                    name[nl2] = '\0';
                    /* trim name */
                    for (long q = 0; q < nl2; q++) if (name[q] >= 'A' && name[q] <= 'Z') name[q] = (char)(name[q] + 32);
                    long vs = j < k ? j + 1 : j;
                    while (vs < k && (headers.data[vs] == ' ' || headers.data[vs] == '\t')) vs++;
                    long vl = k - vs;
                    if (vl > 511) vl = 511;
                    memcpy(val, headers.data + vs, (size_t)vl);
                    val[vl] = '\0';
                    while (vl > 0 && (val[vl-1] == ' ' || val[vl-1] == '\t')) val[--vl] = '\0';
                    /* trim name fully */
                    long ne = (long)strlen(name);
                    while (ne > 0 && (name[ne-1] == ' ' || name[ne-1] == '\t')) name[--ne] = '\0';
                    if (strcmp(name, "content-length") == 0) {
                        char *endp = NULL;
                        long long v = strtoll(val, &endp, 10);
                        if (endp == val || *endp != '\0' || v < 0) {
                            nv_errorf(chk, line, "http_get: invalid Content-Length '%s'", val);
                            nv_sock_close(s);
                            return nv_nil();
                        }
                        content_length = v;
                        have_cl = 1;
                    } else if (strcmp(name, "transfer-encoding") == 0) {
                        char lv[512];
                        for (long q = 0; q <= vl; q++) lv[q] = (val[q] >= 'A' && val[q] <= 'Z') ? (char)(val[q] + 32) : val[q];
                        if (strstr(lv, "chunked")) chunked = 1;
                    }
                }
                start = k + 1;
            }
        }
    }
    NvBuf body;
    nv_buf_init(&body);
    if (chunked) {
        for (;;) {
            NvBuf l;
            nv_buf_init(&l);
            int n = nv_http_readline(s, &l);
            if (n < 0) { nv_net_ioerr("http_get", 0, chk, line); nv_sock_close(s); return nv_nil(); }
            if (n == 0) { nv_errorf(chk, line, "http_get: truncated chunked body"); nv_sock_close(s); return nv_nil(); }
            long te = l.len;
            while (te > 0 && (l.data[te-1] == '\r' || l.data[te-1] == '\n')) te--;
            long sc = 0;
            while (sc < te && l.data[sc] != ';') sc++;
            long sz = 0;
            int anyd = 0;
            for (long q = 0; q < sc; q++) {
                char c = l.data[q];
                if (c == ' ' || c == '\t') continue;
                int dv;
                if (c >= '0' && c <= '9') dv = c - '0';
                else if (c >= 'a' && c <= 'f') dv = c - 'a' + 10;
                else if (c >= 'A' && c <= 'F') dv = c - 'A' + 10;
                else { anyd = -1; break; }
                sz = sz * 16 + dv;
                anyd = 1;
            }
            if (anyd < 0 || !anyd) {
                char st[128];
                long q2 = 0;
                while (q2 < sc && q2 < 127) { st[q2] = l.data[q2]; q2++; }
                st[q2] = '\0';
                nv_errorf(chk, line, "http_get: invalid chunk size '%s'", st);
                nv_sock_close(s);
                return nv_nil();
            }
            if (sz == 0) {
                for (;;) {
                    NvBuf tr;
                    nv_buf_init(&tr);
                    int tn = nv_http_readline(s, &tr);
                    if (tn <= 0) break;
                    if ((tn == 2 && tr.data[0] == '\r' && tr.data[1] == '\n') || (tn == 1 && tr.data[0] == '\n')) break;
                }
                break;
            }
            if (body.len + sz > 8388608) {
                nv_errorf(chk, line, "http_get: response body too large (>%d bytes)", 8388608);
                nv_sock_close(s);
                return nv_nil();
            }
            char *chunk = (char *)nv_alloc((size_t)sz);
            if (nv_http_read_exact(s, chunk, sz) < 0) { nv_net_ioerr("http_get", 0, chk, line); nv_sock_close(s); return nv_nil(); }
            nv_buf_putn(&body, chunk, sz);
            NvBuf end;
            nv_buf_init(&end);
            nv_http_readline(s, &end);
        }
    } else if (have_cl) {
        if (content_length > 8388608) {
            nv_errorf(chk, line, "http_get: response body too large (%lld bytes)", content_length);
            nv_sock_close(s);
            return nv_nil();
        }
        char *buf = (char *)nv_alloc((size_t)content_length);
        if (content_length > 0 && nv_http_read_exact(s, buf, content_length) < 0) {
            nv_net_ioerr("http_get", 0, chk, line);
            nv_sock_close(s);
            return nv_nil();
        }
        nv_buf_putn(&body, buf, content_length);
    } else {
        char tmp[8192];
        for (;;) {
            int n = nv_sock_recv(s, tmp, (int)sizeof tmp);
            if (n == 0) break;
            if (n < 0) break; /* timeout: keep what arrived */
            nv_buf_putn(&body, tmp, n);
            if (body.len > 8388608) {
                nv_errorf(chk, line, "http_get: response body too large (>%d bytes)", 8388608);
                nv_sock_close(s);
                return nv_nil();
            }
        }
    }
    nv_sock_close(s);
    NvBuf text;
    nv_buf_init(&text);
    nv_utf8_lossy(&text, body.data, body.len);
    return nv_val_str(nv_buf_finish(&text));
}
NvVal nv_bi_http_get(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("http_get", argc, 1, chk, line);
    nv_net_gate("http_get", chk, line);
    if (nv_exc) return nv_nil();
    NvStr *url = nv_bi_need_str("http_get", args[0], chk, line);
    if (nv_exc) return nv_nil();
    return nv_http_get_impl(url, chk, line);
}

/* ---- misc builtins (mirror builtins_misc.rs) ---- */
NvVal nv_bi_csv_parse(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("csv_parse", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("csv_parse", args[0], chk, line);
    if (nv_exc) return nv_nil();
    NvArr *rows = nv_arr_new(4);
    if (s->len == 0) return nv_val_arr(rows);
    NvArr *row = nv_arr_new(4);
    NvBuf field;
    nv_buf_init(&field);
    int in_quotes = 0;
    int field_started = 0;
    long i = 0;
    while (i < s->len) {
        long next;
        int c = nv_utf8_decode((const unsigned char *)s->data, s->len, i, &next);
        if (in_quotes) {
            if (c == '"') {
                if (next < s->len && s->data[next] == '"') {
                    nv_buf_putc(&field, '"');
                    i = next + 1;
                } else {
                    in_quotes = 0;
                    if (next < s->len) {
                        char c2 = s->data[next];
                        if (c2 != ',' && c2 != '\n' && c2 != '\r') {
                            long n2;
                            int cp2 = nv_utf8_decode((const unsigned char *)s->data, s->len, next, &n2);
                            char tmp[4];
                            long tn = nv_utf8_encode(cp2, tmp);
                            tmp[tn] = '\0';
                            nv_errorf(chk, line, "csv_parse: unexpected character '%s' after closing quote at byte %ld", tmp, next);
                            return nv_nil();
                        }
                    }
                    i = next;
                }
            } else {
                nv_buf_putn(&field, s->data + i, next - i);
                i = next;
            }
        } else if (c == ',') {
            nv_arr_push(row, nv_val_str(nv_buf_finish(&field)));
            nv_buf_init(&field);
            field_started = 0;
            i = next;
        } else if (c == '\n') {
            nv_arr_push(row, nv_val_str(nv_buf_finish(&field)));
            nv_buf_init(&field);
            nv_arr_push(rows, nv_val_arr(row));
            row = nv_arr_new(4);
            field_started = 0;
            i = next;
        } else if (c == '\r') {
            if (next < s->len && s->data[next] == '\n') i = next + 1;
            else i = next;
            nv_arr_push(row, nv_val_str(nv_buf_finish(&field)));
            nv_buf_init(&field);
            nv_arr_push(rows, nv_val_arr(row));
            row = nv_arr_new(4);
            field_started = 0;
        } else if (c == '"') {
            if (field_started) {
                nv_errorf(chk, line, "csv_parse: quote in unquoted field at byte %ld", i);
                return nv_nil();
            }
            in_quotes = 1;
            field_started = 1;
            i = next;
        } else {
            nv_buf_putn(&field, s->data + i, next - i);
            field_started = 1;
            i = next;
        }
    }
    if (in_quotes) {
        nv_errorf(chk, line, "csv_parse: unterminated quoted field");
        return nv_nil();
    }
    if (field_started || field.len > 0 || row->len > 0) {
        nv_arr_push(row, nv_val_str(nv_buf_finish(&field)));
        nv_arr_push(rows, nv_val_arr(row));
    }
    return nv_val_arr(rows);
}
int nv_misc_csv_cell(NvVal v, NvVal *out, char *why, long whylen) {
    if (v.tag == NV_NIL) { *out = nv_str_from_cstr(""); return 1; }
    if (v.tag == NV_STR || v.tag == NV_INT || v.tag == NV_FLOAT || v.tag == NV_BOOL) {
        *out = nv_val_str(nv_display(v));
        return 1;
    }
    snprintf(why, (size_t)whylen, "cannot be formatted as a CSV field (%s)", nv_type_name(v));
    return 0;
}
void nv_misc_csv_quote(NvBuf *out, NvStr *field) {
    int needs = 0;
    for (long i = 0; i < field->len; i++) {
        char c = field->data[i];
        if (c == ',' || c == '"' || c == '\r' || c == '\n') { needs = 1; break; }
    }
    if (!needs) {
        nv_buf_putn(out, field->data, field->len);
        return;
    }
    nv_buf_putc(out, '"');
    for (long i = 0; i < field->len; i++) {
        if (field->data[i] == '"') nv_buf_putc(out, '"');
        nv_buf_putc(out, field->data[i]);
    }
    nv_buf_putc(out, '"');
}
NvVal nv_bi_csv_format(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("csv_format", argc, 1, chk, line);
    if (nv_exc) return nv_nil();
    if (args[0].tag != NV_ARR) {
        nv_errorf(chk, line, "csv_format: expects an array of arrays, got %s", nv_type_name(args[0]));
        return nv_nil();
    }
    NvArr *rows = args[0].u.a;
    NvBuf out;
    nv_buf_init(&out);
    for (long ri = 0; ri < rows->len; ri++) {
        NvVal rowv = rows->items[ri];
        if (rowv.tag != NV_ARR) {
            nv_errorf(chk, line, "csv_format: row %ld expects an array, got %s", ri, nv_type_name(rowv));
            return nv_nil();
        }
        if (ri > 0) nv_buf_putc(&out, '\n');
        NvArr *cells = rowv.u.a;
        for (long ci = 0; ci < cells->len; ci++) {
            if (ci > 0) nv_buf_putc(&out, ',');
            NvVal raw;
            char why[256];
            if (!nv_misc_csv_cell(cells->items[ci], &raw, why, (long)sizeof why)) {
                nv_errorf(chk, line, "csv_format: row %ld field %ld %s", ri, ci, why);
                return nv_nil();
            }
            nv_misc_csv_quote(&out, raw.u.s);
        }
    }
    return nv_val_str(nv_buf_finish(&out));
}
unsigned long long nv_misc_uuid_counter = 0;
NvVal nv_bi_uuid4(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("uuid4", argc, 0, chk, line);
    (void)args;
    unsigned long long nanos = (unsigned long long)time(NULL) * 1000000000ULL + (unsigned long long)nv_misc_uuid_counter;
#ifdef _WIN32
    unsigned long long pid = (unsigned long long)_getpid();
#else
    unsigned long long pid = (unsigned long long)getpid();
#endif
    unsigned long long seq = nv_misc_uuid_counter++;
    unsigned long long word = nanos ^ ((nanos << 17) | (nanos >> 47)) ^ (pid << 32) ^
                              (seq * 0x9e3779b97f4a7c15ULL);
    unsigned char bytes[16];
    for (int half = 0; half < 2; half++) {
        word += 0x9e3779b97f4a7c15ULL;
        unsigned long long z = word;
        z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9ULL;
        z = (z ^ (z >> 27)) * 0x94d049bb133111ebULL;
        z ^= z >> 31;
        for (int k = 0; k < 8; k++) bytes[half * 8 + k] = (unsigned char)(z >> (8 * k));
    }
    bytes[6] = (unsigned char)((bytes[6] & 0x0F) | 0x40);
    bytes[8] = (unsigned char)((bytes[8] & 0x3F) | 0x80);
    NvBuf out;
    nv_buf_init(&out);
    for (int k = 0; k < 16; k++) {
        if (k == 4 || k == 6 || k == 8 || k == 10) nv_buf_putc(&out, '-');
        char tmp[4];
        snprintf(tmp, sizeof tmp, "%02x", bytes[k]);
        nv_buf_putn(&out, tmp, 2);
    }
    return nv_val_str(nv_buf_finish(&out));
}
NvVal nv_bi_format_float(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("format_float", argc, 2, chk, line);
    long long digits = nv_bi_need_int("format_float", args[1], chk, line);
    if (nv_exc) return nv_nil();
    if (digits < 0 || digits > 100) {
        nv_errorf(chk, line, "format_float: digits must be between 0 and 100");
        return nv_nil();
    }
    if (args[0].tag == NV_INT) {
        char tmp[64];
        snprintf(tmp, sizeof tmp, "%lld", args[0].u.i);
        if (digits == 0) return nv_str_from_cstr(tmp);
        NvBuf b;
        nv_buf_init(&b);
        nv_buf_puts(&b, tmp);
        nv_buf_putc(&b, '.');
        for (long long k = 0; k < digits; k++) nv_buf_putc(&b, '0');
        return nv_val_str(nv_buf_finish(&b));
    }
    double x = nv_bi_need_num("format_float", args[0], chk, line);
    if (nv_exc) return nv_nil();
    if (!isfinite(x)) {
        nv_errorf(chk, line, "format_float: x must be finite");
        return nv_nil();
    }
    char tmp[512];
    snprintf(tmp, sizeof tmp, "%.*f", (int)digits, x);
    return nv_str_from_cstr(tmp);
}
int nv_misc_strict_decimal(const char *s, long len) {
    long i = 0;
    if (i < len && (s[i] == '+' || s[i] == '-')) i++;
    long int_digits = 0;
    while (i < len && s[i] >= '0' && s[i] <= '9') { i++; int_digits++; }
    long frac_digits = 0;
    if (i < len && s[i] == '.') {
        i++;
        while (i < len && s[i] >= '0' && s[i] <= '9') { i++; frac_digits++; }
    }
    if (int_digits == 0 && frac_digits == 0) return 0;
    if (i < len && (s[i] == 'e' || s[i] == 'E')) {
        i++;
        if (i < len && (s[i] == '+' || s[i] == '-')) i++;
        long exp_digits = 0;
        while (i < len && s[i] >= '0' && s[i] <= '9') { i++; exp_digits++; }
        if (exp_digits == 0) return 0;
    }
    return i == len;
}
NvVal nv_bi_parse_float(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("parse_float", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("parse_float", args[0], chk, line);
    if (nv_exc) return nv_nil();
    long a, b;
    nv_trim_bounds(s->data, s->len, &a, &b);
    if (a >= b) {
        nv_errorf(chk, line, "parse_float: empty string");
        return nv_nil();
    }
    char *t = (char *)nv_alloc((size_t)(b - a) + 1);
    memcpy(t, s->data + a, (size_t)(b - a));
    t[b - a] = '\0';
    if (!nv_misc_strict_decimal(t, b - a)) {
        nv_errorf(chk, line, "parse_float: invalid number '%s'", t);
        return nv_nil();
    }
    double v = strtod(t, NULL);
    if (!isfinite(v)) {
        nv_errorf(chk, line, "parse_float: number out of range: '%s'", t);
        return nv_nil();
    }
    return nv_float(v);
}
NvVal nv_bi_hex_dump(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("hex_dump", argc, 1, chk, line);
    if (nv_exc) return nv_nil();
    unsigned char *data = NULL;
    long n = 0;
    if (args[0].tag == NV_STR) {
        n = args[0].u.s->len;
        data = (unsigned char *)args[0].u.s->data;
    } else if (args[0].tag == NV_ARR) {
        NvArr *arr = args[0].u.a;
        data = (unsigned char *)nv_alloc((size_t)(arr->len > 0 ? arr->len : 1));
        for (long i = 0; i < arr->len; i++) {
            NvVal it = arr->items[i];
            if (it.tag == NV_INT && it.u.i >= 0 && it.u.i <= 255) {
                data[i] = (unsigned char)it.u.i;
            } else if (it.tag == NV_INT) {
                nv_errorf(chk, line, "hex_dump: byte at index %ld is out of range: %lld", i, it.u.i);
                return nv_nil();
            } else {
                nv_errorf(chk, line, "hex_dump: byte at index %ld expects an int, got %s", i, nv_type_name(it));
                return nv_nil();
            }
        }
        n = arr->len;
    } else {
        nv_errorf(chk, line, "hex_dump: expects a string or an array of byte ints, got %s", nv_type_name(args[0]));
        return nv_nil();
    }
    NvBuf out;
    nv_buf_init(&out);
    long rows = (n + 15) / 16;
    for (long row = 0; row < rows; row++) {
        if (row > 0) nv_buf_putc(&out, '\n');
        char tmp[32];
        snprintf(tmp, sizeof tmp, "%08lx  ", (unsigned long)(row * 16));
        nv_buf_puts(&out, tmp);
        long base = row * 16;
        for (int i = 0; i < 16; i++) {
            if (base + i < n) {
                snprintf(tmp, sizeof tmp, "%02x ", data[base + i]);
                nv_buf_puts(&out, tmp);
            } else {
                nv_buf_puts(&out, "   ");
            }
            if (i == 7) nv_buf_putc(&out, ' ');
        }
        nv_buf_putc(&out, '|');
        for (long k = base; k < base + 16 && k < n; k++) {
            unsigned char byte = data[k];
            nv_buf_putc(&out, (byte >= 0x20 && byte <= 0x7E) ? (char)byte : '.');
        }
        nv_buf_putc(&out, '|');
    }
    return nv_val_str(nv_buf_finish(&out));
}
NvVal nv_bi_levenshtein(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("levenshtein", argc, 2, chk, line);
    NvStr *a = nv_bi_need_str("levenshtein", args[0], chk, line);
    NvStr *b = nv_bi_need_str("levenshtein", args[1], chk, line);
    if (nv_exc) return nv_nil();
    int *ac, *bc;
    long *aboff, *bboff;
    long alen, blen;
    nv_re_text(a, &ac, &aboff, &alen);
    nv_re_text(b, &bc, &bboff, &blen);
    if (alen == 0) return nv_int(blen);
    if (blen == 0) return nv_int(alen);
    int *longer = alen >= blen ? ac : bc;
    long llen = alen >= blen ? alen : blen;
    int *shorter = alen >= blen ? bc : ac;
    long slen = alen >= blen ? blen : alen;
    long *prev = (long *)nv_alloc(sizeof(long) * (size_t)(slen + 1));
    long *cur = (long *)nv_alloc(sizeof(long) * (size_t)(slen + 1));
    for (long j = 0; j <= slen; j++) prev[j] = j;
    for (long i = 0; i < llen; i++) {
        cur[0] = i + 1;
        for (long j = 0; j < slen; j++) {
            long cost = longer[i] == shorter[j] ? 0 : 1;
            long m = prev[j + 1] + 1;
            if (cur[j] + 1 < m) m = cur[j] + 1;
            if (prev[j] + cost < m) m = prev[j] + cost;
            cur[j + 1] = m;
        }
        long *t = prev;
        prev = cur;
        cur = t;
    }
    return nv_int(prev[slen]);
}
NvVal nv_bi_slugify(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("slugify", argc, 1, chk, line);
    NvStr *s = nv_bi_need_str("slugify", args[0], chk, line);
    if (nv_exc) return nv_nil();
    NvBuf out;
    nv_buf_init(&out);
    int pending_dash = 0;
    long i = 0;
    while (i < s->len) {
        long next;
        int c = nv_utf8_decode((const unsigned char *)s->data, s->len, i, &next);
        if (nv_cp_is_alpha(c) || nv_cp_is_numeric(c)) {
            if (pending_dash && out.len > 0) nv_buf_putc(&out, '-');
            pending_dash = 0;
            char tmp[8];
            long n = nv_cp_lower_full(c, tmp);
            nv_buf_putn(&out, tmp, n);
        } else {
            pending_dash = 1;
        }
        i = next;
    }
    return nv_val_str(nv_buf_finish(&out));
}
NvVal nv_bi_truncate_words(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("truncate_words", argc, 2, chk, line);
    NvStr *s = nv_bi_need_str("truncate_words", args[0], chk, line);
    long long nn = nv_bi_need_int("truncate_words", args[1], chk, line);
    if (nv_exc) return nv_nil();
    if (nn < 0) {
        nv_errorf(chk, line, "truncate_words: n must be a non-negative int");
        return nv_nil();
    }
    /* words = whitespace split */
    long nwords = 0;
    long *starts = NULL, *ends = NULL;
    long i = 0;
    while (i < s->len) {
        long next;
        int c = nv_utf8_decode((const unsigned char *)s->data, s->len, i, &next);
        if (nv_is_ws_cp(c)) { i = next; continue; }
        long ws = i;
        while (i < s->len) {
            long n2;
            int c2 = nv_utf8_decode((const unsigned char *)s->data, s->len, i, &n2);
            if (nv_is_ws_cp(c2)) break;
            i = n2;
        }
        starts = (long *)nv_realloc(starts, sizeof(long) * (size_t)(nwords + 1));
        ends = (long *)nv_realloc(ends, sizeof(long) * (size_t)(nwords + 1));
        starts[nwords] = ws;
        ends[nwords] = i;
        nwords++;
    }
    long take = nn >= nwords ? nwords : (long)nn;
    NvBuf out;
    nv_buf_init(&out);
    for (long k = 0; k < take; k++) {
        if (k > 0) nv_buf_putc(&out, ' ');
        nv_buf_putn(&out, s->data + starts[k], ends[k] - starts[k]);
    }
    if (take < nwords) nv_buf_puts(&out, "...");
    return nv_val_str(nv_buf_finish(&out));
}
NvVal nv_bi_percent(int argc, NvVal *args, const char *chk, int line) {
    nv_bi_arity("percent", argc, 2, chk, line);
    double part = nv_bi_need_num("percent", args[0], chk, line);
    double whole = nv_bi_need_num("percent", args[1], chk, line);
    if (nv_exc) return nv_nil();
    if (whole == 0.0) {
        nv_errorf(chk, line, "percent: whole must not be zero");
        return nv_nil();
    }
    double v = part / whole * 100.0;
    if (!isfinite(v)) {
        nv_errorf(chk, line, "percent: result is not a finite number");
        return nv_nil();
    }
    char t[64];
    snprintf(t, sizeof t, "%.2f", v);
    if (strchr(t, '.')) {
        long l = (long)strlen(t);
        while (l > 0 && t[l - 1] == '0') t[--l] = '\0';
        if (l > 0 && t[l - 1] == '.') t[--l] = '\0';
    }
    if (strcmp(t, "-0") == 0) snprintf(t, sizeof t, "0");
    NvBuf out;
    nv_buf_init(&out);
    nv_buf_puts(&out, t);
    nv_buf_putc(&out, '%');
    return nv_val_str(nv_buf_finish(&out));
}

/* ---- destructuring helpers (mirror Op::UnpackArray / Op::UnpackMap) ---- */
NvArr *nv_unpack_array(NvVal v, long n, const char *chk, int line) {
    if (v.tag != NV_ARR) {
        nv_errorf(chk, line, "cannot destructure %s as array", nv_type_name(v));
        return NULL;
    }
    if (v.u.a->len < n) {
        nv_errorf(chk, line, "cannot destructure array of length %ld into %ld element(s)", v.u.a->len, n);
        return NULL;
    }
    return v.u.a;
}
NvMap *nv_unpack_map(NvVal v, const char *chk, int line) {
    if (v.tag != NV_MAP) {
        nv_errorf(chk, line, "cannot destructure %s as map", nv_type_name(v));
        return NULL;
    }
    return v.u.m;
}
NvVal nv_unpack_map_key(NvMap *m, const char *key, const char *chk, int line) {
    int found;
    NvVal v = nv_map_get(m, nv_str_from_cstr(key), &found);
    if (!found) {
        nv_errorf(chk, line, "key not found: %s", key);
        return nv_nil();
    }
    return v;
}

/* ---- builtin dispatch by id ---- */
NvVal nv_builtin_dispatch(int id, int argc, NvVal *args, const char *chk, int line) {
    /* Pad short argument lists so a helper that keeps reading after an arity
       error sees nil instead of out-of-bounds memory. */
    NvVal padded[8];
    if (argc < 8) {
        for (int k = 0; k < 8; k++) padded[k] = k < argc ? args[k] : nv_nil();
        args = padded;
    }
    switch (id) {
        case 0: return nv_bi_print(argc, args, chk, line);
        case 1: return nv_bi_len(argc, args, chk, line);
        case 2: return nv_bi_push(argc, args, chk, line);
        case 3: return nv_bi_pop(argc, args, chk, line);
        case 4: return nv_bi_str(argc, args, chk, line);
        case 5: return nv_bi_int(argc, args, chk, line);
        case 6: return nv_bi_float(argc, args, chk, line);
        case 7: return nv_bi_type(argc, args, chk, line);
        case 8: return nv_bi_assert(argc, args, chk, line);
        case 9: return nv_bi_range(argc, args, chk, line);
        case 10: return nv_bi_split(argc, args, chk, line);
        case 11: return nv_bi_join(argc, args, chk, line);
        case 12: return nv_bi_upper(argc, args, chk, line);
        case 13: return nv_bi_lower(argc, args, chk, line);
        case 14: return nv_bi_trim(argc, args, chk, line);
        case 15: return nv_bi_replace(argc, args, chk, line);
        case 16: return nv_bi_contains(argc, args, chk, line);
        case 17: return nv_bi_starts_with(argc, args, chk, line);
        case 18: return nv_bi_ends_with(argc, args, chk, line);
        case 19: return nv_bi_index_of(argc, args, chk, line);
        case 20: return nv_bi_substr(argc, args, chk, line);
        case 21: return nv_bi_chars(argc, args, chk, line);
        case 22: return nv_bi_ord(argc, args, chk, line);
        case 23: return nv_bi_chr(argc, args, chk, line);
        case 24: return nv_bi_repeat(argc, args, chk, line);
        case 25: return nv_bi_lines(argc, args, chk, line);
        case 26: return nv_bi_slice(argc, args, chk, line);
        case 27: return nv_bi_sort(argc, args, chk, line);
        case 28: return nv_bi_reverse(argc, args, chk, line);
        case 29: return nv_bi_sum(argc, args, chk, line);
        case 30: return nv_bi_find(argc, args, chk, line);
        case 31: return nv_bi_abs(argc, args, chk, line);
        case 32: return nv_bi_min(argc, args, chk, line);
        case 33: return nv_bi_max(argc, args, chk, line);
        case 34: return nv_bi_floor(argc, args, chk, line);
        case 35: return nv_bi_ceil(argc, args, chk, line);
        case 36: return nv_bi_round(argc, args, chk, line);
        case 37: return nv_bi_sqrt(argc, args, chk, line);
        case 38: return nv_bi_pow(argc, args, chk, line);
        case 39: return nv_bi_time_ms(argc, args, chk, line);
        case 40: return nv_bi_eprint(argc, args, chk, line);
        case 41: return nv_bi_env(argc, args, chk, line);
        case 42: return nv_bi_map(argc, args, chk, line);
        case 43: return nv_bi_keys(argc, args, chk, line);
        case 44: return nv_bi_values(argc, args, chk, line);
        case 45: return nv_bi_has(argc, args, chk, line);
        case 46: return nv_bi_del(argc, args, chk, line);
        case 47: return nv_bi_get(argc, args, chk, line);
        case 48: return nv_bi_split_whitespace(argc, args, chk, line);
        case 49: return nv_bi_split_once(argc, args, chk, line);
        case 50: return nv_bi_trim_start(argc, args, chk, line);
        case 51: return nv_bi_trim_end(argc, args, chk, line);
        case 52: return nv_bi_pad_left(argc, args, chk, line);
        case 53: return nv_bi_pad_right(argc, args, chk, line);
        case 54: return nv_bi_count(argc, args, chk, line);
        case 55: return nv_bi_find_last(argc, args, chk, line);
        case 56: return nv_bi_is_digit(argc, args, chk, line);
        case 57: return nv_bi_is_alpha(argc, args, chk, line);
        case 58: return nv_bi_is_alnum(argc, args, chk, line);
        case 59: return nv_bi_is_space(argc, args, chk, line);
        case 60: return nv_bi_is_upper(argc, args, chk, line);
        case 61: return nv_bi_is_lower(argc, args, chk, line);
        case 62: return nv_bi_capitalize(argc, args, chk, line);
        case 63: return nv_bi_truncate(argc, args, chk, line);
        case 64: return nv_bi_base64_encode(argc, args, chk, line);
        case 65: return nv_bi_base64_decode(argc, args, chk, line);
        case 66: return nv_bi_hex_encode(argc, args, chk, line);
        case 67: return nv_bi_hex_decode(argc, args, chk, line);
        case 68: return nv_bi_url_encode(argc, args, chk, line);
        case 69: return nv_bi_url_decode(argc, args, chk, line);
        case 70: return nv_bi_json_parse(argc, args, chk, line);
        case 71: return nv_bi_json_stringify(argc, args, chk, line);
        case 72: return nv_bi_json_pretty(argc, args, chk, line);
        case 73: return nv_bi_json_valid(argc, args, chk, line);
        case 74: return nv_bi_sha256(argc, args, chk, line);
        case 75: return nv_bi_sha1(argc, args, chk, line);
        case 76: return nv_bi_md5(argc, args, chk, line);
        case 77: return nv_bi_crc32(argc, args, chk, line);
        case 78: return nv_bi_adler32(argc, args, chk, line);
        case 79: return nv_bi_hmac_sha256(argc, args, chk, line);
        case 80: return nv_bi_rand_seed(argc, args, chk, line);
        case 81: return nv_bi_rand_int(argc, args, chk, line);
        case 82: return nv_bi_rand_float(argc, args, chk, line);
        case 83: return nv_bi_rand_hex(argc, args, chk, line);
        case 84: return nv_bi_rand_below(argc, args, chk, line);
        case 85: return nv_bi_sin(argc, args, chk, line);
        case 86: return nv_bi_cos(argc, args, chk, line);
        case 87: return nv_bi_tan(argc, args, chk, line);
        case 88: return nv_bi_asin(argc, args, chk, line);
        case 89: return nv_bi_acos(argc, args, chk, line);
        case 90: return nv_bi_atan(argc, args, chk, line);
        case 91: return nv_bi_atan2(argc, args, chk, line);
        case 92: return nv_bi_ln(argc, args, chk, line);
        case 93: return nv_bi_log10(argc, args, chk, line);
        case 94: return nv_bi_log2(argc, args, chk, line);
        case 95: return nv_bi_exp(argc, args, chk, line);
        case 96: return nv_bi_trunc(argc, args, chk, line);
        case 97: return nv_bi_sign(argc, args, chk, line);
        case 98: return nv_bi_clamp(argc, args, chk, line);
        case 99: return nv_bi_lerp(argc, args, chk, line);
        case 100: return nv_bi_hypot(argc, args, chk, line);
        case 101: return nv_bi_deg(argc, args, chk, line);
        case 102: return nv_bi_rad(argc, args, chk, line);
        case 103: return nv_bi_read_file(argc, args, chk, line);
        case 104: return nv_bi_write_file(argc, args, chk, line);
        case 105: return nv_bi_append_file(argc, args, chk, line);
        case 106: return nv_bi_file_exists(argc, args, chk, line);
        case 107: return nv_bi_remove_file(argc, args, chk, line);
        case 108: return nv_bi_list_dir(argc, args, chk, line);
        case 109: return nv_bi_read_line(argc, args, chk, line);
        case 110: return nv_bi_read_all(argc, args, chk, line);
        case 111: return nv_bi_args(argc, args, chk, line);
        case 112: return nv_bi_exit(argc, args, chk, line);
        case 113: return nv_bi_cwd(argc, args, chk, line);
        case 114: return nv_bi_mkdir(argc, args, chk, line);
        case 115: return nv_bi_temp_dir(argc, args, chk, line);
        case 116: return nv_bi_re_match(argc, args, chk, line);
        case 117: return nv_bi_re_find(argc, args, chk, line);
        case 118: return nv_bi_re_find_all(argc, args, chk, line);
        case 119: return nv_bi_re_replace(argc, args, chk, line);
        case 120: return nv_bi_re_split(argc, args, chk, line);
        case 121: return nv_bi_re_groups(argc, args, chk, line);
        case 134: return nv_bi_path_join(argc, args, chk, line);
        case 135: return nv_bi_basename(argc, args, chk, line);
        case 136: return nv_bi_dirname(argc, args, chk, line);
        case 137: return nv_bi_extension(argc, args, chk, line);
        case 138: return nv_bi_path_normalize(argc, args, chk, line);
        case 139: return nv_bi_path_absolute(argc, args, chk, line);
        case 140: return nv_bi_now_ms(argc, args, chk, line);
        case 141: return nv_bi_date_parts(argc, args, chk, line);
        case 142: return nv_bi_time_format(argc, args, chk, line);
        case 143: return nv_bi_days_in_month(argc, args, chk, line);
        case 144: return nv_bi_is_leap(argc, args, chk, line);
        case 145: return nv_bi_platform(argc, args, chk, line);
        case 146: return nv_bi_arch(argc, args, chk, line);
        case 147: return nv_bi_cpu_count(argc, args, chk, line);
        case 148: return nv_bi_sleep_ms(argc, args, chk, line);
        case 149: return nv_bi_env_all(argc, args, chk, line);
        case 150: return nv_bi_hostname(argc, args, chk, line);
        case 151: return nv_bi_username(argc, args, chk, line);
        case 152: return nv_bi_home_dir(argc, args, chk, line);
        case 153: return nv_bi_exe_path(argc, args, chk, line);
        case 154: return nv_bi_pid(argc, args, chk, line);
        case 155: return nv_bi_popcount(argc, args, chk, line);
        case 156: return nv_bi_clz(argc, args, chk, line);
        case 157: return nv_bi_ctz(argc, args, chk, line);
        case 158: return nv_bi_bit_length(argc, args, chk, line);
        case 159: return nv_bi_rotl(argc, args, chk, line);
        case 160: return nv_bi_rotr(argc, args, chk, line);
        case 161: return nv_bi_bit_get(argc, args, chk, line);
        case 162: return nv_bi_bit_set(argc, args, chk, line);
        case 163: return nv_bi_bit_clear(argc, args, chk, line);
        case 164: return nv_bi_swap_bytes(argc, args, chk, line);
        case 165: return nv_bi_reverse_bits(argc, args, chk, line);
        case 166: return nv_bi_tcp_connect(argc, args, chk, line);
        case 167: return nv_bi_tcp_send(argc, args, chk, line);
        case 168: return nv_bi_tcp_recv(argc, args, chk, line);
        case 169: return nv_bi_tcp_close(argc, args, chk, line);
        case 170: return nv_bi_tcp_shutdown(argc, args, chk, line);
        case 171: return nv_bi_http_get(argc, args, chk, line);
        case 172: return nv_bi_dns_lookup(argc, args, chk, line);
        case 173: return nv_bi_local_ip(argc, args, chk, line);
        case 174: return nv_bi_set_timeout(argc, args, chk, line);
        case 175: return nv_bi_csv_parse(argc, args, chk, line);
        case 176: return nv_bi_csv_format(argc, args, chk, line);
        case 177: return nv_bi_uuid4(argc, args, chk, line);
        case 178: return nv_bi_format_float(argc, args, chk, line);
        case 179: return nv_bi_parse_float(argc, args, chk, line);
        case 180: return nv_bi_hex_dump(argc, args, chk, line);
        case 181: return nv_bi_levenshtein(argc, args, chk, line);
        case 182: return nv_bi_slugify(argc, args, chk, line);
        case 183: return nv_bi_truncate_words(argc, args, chk, line);
        case 184: return nv_bi_percent(argc, args, chk, line);
        case 122: return nv_bi_format(argc, args, chk, line);
        case 123: return nv_bi_pad_center(argc, args, chk, line);
        case 124: return nv_bi_commafy(argc, args, chk, line);
        case 125: return nv_bi_bytes(argc, args, chk, line);
        case 126: return nv_bi_plural(argc, args, chk, line);
        case 127: return nv_bi_title_case(argc, args, chk, line);
        case 128: return nv_bi_snake_case(argc, args, chk, line);
        case 129: return nv_bi_camel_case(argc, args, chk, line);
        case 130: return nv_bi_kebab_case(argc, args, chk, line);
        case 131: return nv_bi_wrap(argc, args, chk, line);
        case 132: return nv_bi_indent(argc, args, chk, line);
        case 133: return nv_bi_center_block(argc, args, chk, line);
        default:
            nv_errorf(chk, line, "unknown builtin %d", id);
            return nv_nil();
    }
}
/* ---- end nova C runtime prelude ---- */
"####;

// ---------------------------------------------------------------------------
// Function collection (mirrors compiler.rs hoisting: nested fn become global)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct FnInfo {
    name: String,
    params: Vec<String>,
    body: Vec<Stmt>,
    line: usize,
}

fn collect_fns(stmts: &[Stmt], out: &mut Vec<FnInfo>) -> Result<(), String> {
    for s in stmts {
        collect_fn_stmt(s, out)?;
    }
    Ok(())
}

fn collect_fn_stmt(s: &Stmt, out: &mut Vec<FnInfo>) -> Result<(), String> {
    match s {
        Stmt::Fn {
            name,
            params,
            body,
            line,
            ..
        } => {
            if out.iter().any(|f| &f.name == name) {
                return Err(format!("line {}: duplicate function '{}'", line, name));
            }
            if params.len() > 255 {
                return Err(format!(
                    "line {}: function '{}' has too many parameters",
                    line, name
                ));
            }
            out.push(FnInfo {
                name: name.clone(),
                params: params.clone(),
                body: body.clone(),
                line: *line,
            });
            collect_fns(body, out)?;
        }
        Stmt::If { then, els, .. } => {
            collect_fns(then, out)?;
            if let Some(e) = els {
                collect_fns(e, out)?;
            }
        }
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } => collect_fns(body, out)?,
        Stmt::For { body, .. } => collect_fns(body, out)?,
        Stmt::Try {
            body,
            catch_body,
            finally_body,
            ..
        } => {
            collect_fns(body, out)?;
            collect_fns(catch_body, out)?;
            if let Some(f) = finally_body {
                collect_fns(f, out)?;
            }
        }
        Stmt::Block(b) => collect_fns(b, out)?,
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Validation (same compile-time errors as compiler.rs)
// ---------------------------------------------------------------------------

fn validate_expr(e: &Expr, in_fn: bool, loops: usize, out: &mut Option<String>) {
    if out.is_some() {
        return;
    }
    match e {
        Expr::Call { callee, args, line } => {
            if args.len() > 255 {
                *out = Some(format!("line {}: too many arguments (max 255)", line));
                return;
            }
            validate_expr(callee, in_fn, loops, out);
            for a in args {
                validate_expr(a, in_fn, loops, out);
            }
        }
        Expr::MethodCall { target, args, line, .. } => {
            if args.len() > 254 {
                *out = Some(format!("line {}: too many arguments (max 254)", line));
                return;
            }
            validate_expr(target, in_fn, loops, out);
            for a in args {
                validate_expr(a, in_fn, loops, out);
            }
        }
        Expr::Unary { expr, .. } => validate_expr(expr, in_fn, loops, out),
        Expr::Binary { left, right, .. } => {
            validate_expr(left, in_fn, loops, out);
            validate_expr(right, in_fn, loops, out);
        }
        Expr::Index { target, index, .. } => {
            validate_expr(target, in_fn, loops, out);
            validate_expr(index, in_fn, loops, out);
        }
        Expr::Array(items) => {
            for it in items {
                validate_expr(it, in_fn, loops, out);
            }
        }
        Expr::MapLit(pairs, line) => {
            if pairs.len() > 32767 {
                *out = Some(format!(
                    "line {}: too many entries in map literal (max 32767)",
                    line
                ));
                return;
            }
            for (k, v) in pairs {
                validate_expr(k, in_fn, loops, out);
                validate_expr(v, in_fn, loops, out);
            }
        }
        Expr::Range(a, b) => {
            validate_expr(a, in_fn, loops, out);
            validate_expr(b, in_fn, loops, out);
        }
        Expr::Ternary {
            cond,
            then_expr,
            else_expr,
            ..
        } => {
            validate_expr(cond, in_fn, loops, out);
            validate_expr(then_expr, in_fn, loops, out);
            validate_expr(else_expr, in_fn, loops, out);
        }
        Expr::Match {
            scrutinee,
            arms,
            line,
        } => {
            validate_expr(scrutinee, in_fn, loops, out);
            for arm in arms {
                if let Err(msg) = arm.binding_names() {
                    *out = Some(format!("line {}: {}", line, msg));
                    return;
                }
                for p in &arm.patterns {
                    validate_expr(p, in_fn, loops, out);
                }
                if let Some(g) = &arm.guard {
                    validate_expr(g, in_fn, loops, out);
                }
                if let Some(stmts) = &arm.block {
                    validate_stmts(stmts, in_fn, loops, out);
                }
                validate_expr(&arm.body, in_fn, loops, out);
            }
        }
        Expr::FnLit { body, .. } => {
            // A lambda body is a function context of its own: returns are
            // legal, loops start empty (mirrors compile_lambda_body).
            validate_stmts(body, true, 0, out);
        }
        _ => {}
    }
}

fn validate_stmts(stmts: &[Stmt], in_fn: bool, loops: usize, out: &mut Option<String>) {
    if out.is_some() {
        return;
    }
    for s in stmts {
        match s {
            Stmt::Let { init, .. } => validate_expr(init, in_fn, loops, out),
            Stmt::Import { .. } => {}
            Stmt::Fn { .. } => {}
            Stmt::If {
                cond, then, els, ..
            } => {
                validate_expr(cond, in_fn, loops, out);
                validate_stmts(then, in_fn, loops, out);
                if let Some(e) = els {
                    validate_stmts(e, in_fn, loops, out);
                }
            }
            Stmt::While { cond, body, .. } | Stmt::DoWhile { cond, body, .. } => {
                validate_expr(cond, in_fn, loops, out);
                validate_stmts(body, in_fn, loops + 1, out);
            }
            Stmt::For { iter, body, .. } => {
                validate_expr(iter, in_fn, loops, out);
                validate_stmts(body, in_fn, loops + 1, out);
            }
            Stmt::Return { value, line } => {
                if !in_fn {
                    *out = Some(format!("line {}: 'return' outside of a function", line));
                    return;
                }
                if let Some(v) = value {
                    validate_expr(v, in_fn, loops, out);
                }
            }
            Stmt::Break { line, .. } => {
                if loops == 0 {
                    *out = Some(format!("line {}: 'break' outside of a loop", line));
                    return;
                }
            }
            Stmt::Continue { line, .. } => {
                if loops == 0 {
                    *out = Some(format!("line {}: 'continue' outside of a loop", line));
                    return;
                }
            }
            Stmt::Assign { target, value, .. } => {
                match target {
                    AssignTarget::Var(_) => {}
                    AssignTarget::Index { target, index } => {
                        validate_expr(target, in_fn, loops, out);
                        validate_expr(index, in_fn, loops, out);
                    }
                }
                validate_expr(value, in_fn, loops, out);
            }
            Stmt::ExprStmt { expr, .. } => validate_expr(expr, in_fn, loops, out),
            Stmt::Throw { value, .. } => validate_expr(value, in_fn, loops, out),
            Stmt::Try {
                body,
                catch_body,
                finally_body,
                ..
            } => {
                validate_stmts(body, in_fn, loops, out);
                validate_stmts(catch_body, in_fn, loops, out);
                if let Some(f) = finally_body {
                    validate_stmts(f, in_fn, loops, out);
                }
            }
            Stmt::Block(b) => validate_stmts(b, in_fn, loops, out),
        }
        if out.is_some() {
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// Global-name analysis: which names are written as globals
// ---------------------------------------------------------------------------

fn resolve_name(name: &str, scopes: &[HashSet<String>]) -> bool {
    for sc in scopes.iter().rev() {
        if sc.contains(name) {
            return true;
        }
    }
    false
}

fn analyze_stmts(
    stmts: &[Stmt],
    in_fn: bool,
    scopes: &mut Vec<HashSet<String>>,
    globals: &mut HashSet<String>,
) {
    for s in stmts {
        match s {
            Stmt::Let { name, kind, init, .. } => {
                let names: Vec<&String> = match kind {
                    ast::LetKind::Plain | ast::LetKind::Const => vec![name],
                    ast::LetKind::Array(ns) | ast::LetKind::Map(ns) => ns.iter().collect(),
                };
                if in_fn {
                    let sc = scopes.last_mut().unwrap();
                    for n in names {
                        sc.insert(n.clone());
                    }
                } else {
                    for n in names {
                        globals.insert(n.clone());
                    }
                }
                analyze_expr(init, in_fn, scopes, globals);
            }
            Stmt::If { cond, then, els, .. } => {
                analyze_expr(cond, in_fn, scopes, globals);
                scopes.push(HashSet::new());
                analyze_stmts(then, in_fn, scopes, globals);
                scopes.pop();
                if let Some(e) = els {
                    scopes.push(HashSet::new());
                    analyze_stmts(e, in_fn, scopes, globals);
                    scopes.pop();
                }
            }
            Stmt::While { cond, body, .. } | Stmt::DoWhile { cond, body, .. } => {
                analyze_expr(cond, in_fn, scopes, globals);
                scopes.push(HashSet::new());
                analyze_stmts(body, in_fn, scopes, globals);
                scopes.pop();
            }
            Stmt::For { var, iter, body, .. } => {
                analyze_expr(iter, in_fn, scopes, globals);
                scopes.push(HashSet::new());
                scopes.last_mut().unwrap().insert(var.clone());
                scopes.push(HashSet::new());
                analyze_stmts(body, in_fn, scopes, globals);
                scopes.pop();
                scopes.pop();
            }
            Stmt::Assign { target, value, .. } => {
                match target {
                    AssignTarget::Var(name) => {
                        if !resolve_name(name, scopes) {
                            globals.insert(name.clone());
                        }
                    }
                    AssignTarget::Index { target, index } => {
                        analyze_expr(target, in_fn, scopes, globals);
                        analyze_expr(index, in_fn, scopes, globals);
                    }
                }
                analyze_expr(value, in_fn, scopes, globals);
            }
            Stmt::Try {
                body,
                catch_name,
                catch_body,
                finally_body,
                ..
            } => {
                scopes.push(HashSet::new());
                analyze_stmts(body, in_fn, scopes, globals);
                scopes.pop();
                scopes.push(HashSet::new());
                scopes.last_mut().unwrap().insert(catch_name.clone());
                analyze_stmts(catch_body, in_fn, scopes, globals);
                scopes.pop();
                if let Some(f) = finally_body {
                    scopes.push(HashSet::new());
                    analyze_stmts(f, in_fn, scopes, globals);
                    scopes.pop();
                }
            }
            Stmt::Block(b) => {
                scopes.push(HashSet::new());
                analyze_stmts(b, in_fn, scopes, globals);
                scopes.pop();
            }
            Stmt::ExprStmt { expr, .. } => analyze_expr(expr, in_fn, scopes, globals),
            Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    analyze_expr(v, in_fn, scopes, globals);
                }
            }
            Stmt::Throw { value, .. } => analyze_expr(value, in_fn, scopes, globals),
            _ => {}
        }
    }
}

/// Walk an expression for global-name analysis. Only match block arms can
/// contain statements, so the walk focuses on reaching them with the right
/// scopes (arm bindings are locals; a `let` in a block arm mirrors the
/// compiler's `in_function` context).
fn analyze_expr(
    e: &Expr,
    in_fn: bool,
    scopes: &mut Vec<HashSet<String>>,
    globals: &mut HashSet<String>,
) {
    match e {
        Expr::Unary { expr, .. } => analyze_expr(expr, in_fn, scopes, globals),
        Expr::Binary { left, right, .. } => {
            analyze_expr(left, in_fn, scopes, globals);
            analyze_expr(right, in_fn, scopes, globals);
        }
        Expr::Call { callee, args, .. } => {
            analyze_expr(callee, in_fn, scopes, globals);
            for a in args {
                analyze_expr(a, in_fn, scopes, globals);
            }
        }
        Expr::Index { target, index, .. } | Expr::OptIndex { target, index, .. } => {
            analyze_expr(target, in_fn, scopes, globals);
            analyze_expr(index, in_fn, scopes, globals);
        }
        Expr::MethodCall { target, args, .. } => {
            analyze_expr(target, in_fn, scopes, globals);
            for a in args {
                analyze_expr(a, in_fn, scopes, globals);
            }
        }
        Expr::Array(items) => {
            for it in items {
                analyze_expr(it, in_fn, scopes, globals);
            }
        }
        Expr::MapLit(pairs, _) => {
            for (k, v) in pairs {
                analyze_expr(k, in_fn, scopes, globals);
                analyze_expr(v, in_fn, scopes, globals);
            }
        }
        Expr::Range(a, b) => {
            analyze_expr(a, in_fn, scopes, globals);
            analyze_expr(b, in_fn, scopes, globals);
        }
        Expr::Ternary {
            cond,
            then_expr,
            else_expr,
            ..
        } => {
            analyze_expr(cond, in_fn, scopes, globals);
            analyze_expr(then_expr, in_fn, scopes, globals);
            analyze_expr(else_expr, in_fn, scopes, globals);
        }
        Expr::FnLit { params, body, .. } => {
            scopes.push(params.iter().cloned().collect());
            analyze_stmts(body, true, scopes, globals);
            scopes.pop();
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            analyze_expr(scrutinee, in_fn, scopes, globals);
            for arm in arms {
                scopes.push(arm.binding_names().unwrap_or_default().into_iter().collect());
                for p in &arm.patterns {
                    analyze_expr(p, in_fn, scopes, globals);
                }
                if let Some(g) = &arm.guard {
                    analyze_expr(g, in_fn, scopes, globals);
                }
                if let Some(stmts) = &arm.block {
                    analyze_stmts(stmts, in_fn, scopes, globals);
                }
                analyze_expr(&arm.body, in_fn, scopes, globals);
                scopes.pop();
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// C emitter
// ---------------------------------------------------------------------------

fn c_str_lit(s: &str) -> String {
    let mut out = String::from("\"");
    for b in s.bytes() {
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            0x20..=0x7e => out.push(b as char),
            _ => out.push_str(&format!("\\{:03o}", b)),
        }
    }
    out.push('"');
    out
}

struct Cg {
    out: String,
    tmp: usize,
    var: usize,
    chunk: String,
    in_function: bool,
    in_lambda: bool,
    scopes: Vec<HashMap<String, String>>,
    fns: Vec<FnInfo>,
    fn_index: HashMap<String, usize>,
    globals_written: HashSet<String>,
    /// First unsupported v0.3 construct hit during emission (e.g. closures).
    unsupported: Option<String>,
    /// Catch labels of the try blocks lexically enclosing the current point.
    catch_labels: Vec<String>,
    /// Enclosing finally blocks: (catch_labels depth including fin_err handler, statements).
    finally_stack: Vec<(usize, Vec<Stmt>)>,
    /// Handler depth at the entry of each enclosing loop (for break/continue).
    loop_try_depths: Vec<usize>,
    /// Active loops for labeled break/continue: (label, break label, continue
    /// label, handler depth at loop entry).
    loop_labels: Vec<(Option<String>, String, String, usize)>,
    /// One entry per lambda literal, in creation order.
    closures: Vec<ClosureInfo>,
}

/// A lambda chunk compiled to its own C function.
struct ClosureInfo {
    name: String,
    arity: usize,
    ncap: usize,
    body: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hof {
    Map,
    Filter,
    ForEach,
    Reduce,
}

fn hof_kind(name: &str) -> Option<Hof> {
    match name {
        "map" => Some(Hof::Map),
        "filter" => Some(Hof::Filter),
        "for_each" => Some(Hof::ForEach),
        "reduce" => Some(Hof::Reduce),
        _ => None,
    }
}

#[allow(dead_code)]
fn _silence_fninfo_line(f: &FnInfo) -> usize {
    f.line
}

impl Cg {
    fn emit(&mut self, s: &str) {
        self.out.push_str(s);
        self.out.push('\n');
    }
    fn temp(&mut self) -> String {
        self.tmp += 1;
        format!("t{}", self.tmp)
    }
    fn errctx(&self, line: usize) -> String {
        format!("\"{}\", {}", self.chunk, line)
    }
    fn resolve(&self, name: &str) -> Option<String> {
        for sc in self.scopes.iter().rev() {
            if let Some(c) = sc.get(name) {
                return Some(c.clone());
            }
        }
        None
    }

    /// After an operation that can raise: unwind to the innermost catch label
    /// of this function, else leave the function, else report at top level.
    fn check_exc(&mut self) {
        if let Some(l) = self.catch_labels.last().cloned() {
            self.emit(&format!("if (nv_exc) goto {};", l));
        } else if self.in_function {
            self.emit("if (nv_exc) return nv_nil();");
        } else {
            self.emit("if (nv_exc) nv_report_uncaught();");
        }
    }

    /// Declaration-order key of a local: the C name ends with the counter
    /// value assigned when it was declared (`v_<name>_<n>`).
    fn local_slot(cname: &str) -> usize {
        cname
            .rsplit('_')
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    }

    /// Visible locals captured by a lambda, innermost binding per name,
    /// ordered by declaration (mirrors MakeClosure in compiler.rs).
    fn collect_captures(&self, params: &[String]) -> Vec<(String, String)> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut caps: Vec<(String, String)> = Vec::new();
        for sc in self.scopes.iter().rev() {
            for (name, cname) in sc {
                if params.contains(name) || seen.contains(name) {
                    continue;
                }
                seen.insert(name.clone());
                caps.push((name.clone(), cname.clone()));
            }
        }
        caps.sort_by_key(|(_, cname)| Self::local_slot(cname));
        caps
    }

    // ----- expressions -----

    fn expr(&mut self, e: &Expr, fb: usize) -> String {
        match e {
            Expr::Int(i) => {
                if *i == i64::MIN {
                    "nv_int((-9223372036854775807LL - 1))".to_string()
                } else {
                    format!("nv_int({}LL)", i)
                }
            }
            Expr::Float(f) => format!("nv_float_bits(0x{:016x}ULL)", f.to_bits()),
            Expr::Str(s) => format!("nv_str_lit({}, {})", c_str_lit(s), s.len()),
            Expr::Bool(b) => format!("nv_bool({})", if *b { 1 } else { 0 }),
            Expr::Nil => "nv_nil()".to_string(),
            Expr::Var(name) => {
                if let Some(c) = self.resolve(name) {
                    return c;
                }
                if self.globals_written.contains(name) {
                    // VM globals start absent: reading an unassigned one errors.
                    let t = self.temp();
                    let ctx = self.errctx(fb);
                    self.emit(&format!(
                        "NvVal {} = nv_global_get(g_{}, g_{}_def, {}, {});",
                        t,
                        name,
                        name,
                        c_str_lit(name),
                        ctx
                    ));
                    self.check_exc();
                    return t;
                }
                if self.fn_index.contains_key(name) {
                    return format!("nv_val_fn(&nvf_{})", name);
                }
                if builtin_id(name).is_some() {
                    return format!("nv_val_builtin({})", builtin_id(name).unwrap());
                }
                let t = self.temp();
                let ctx = self.errctx(fb);
                self.emit(&format!(
                    "NvVal {} = nv_undefined({}, {});",
                    t,
                    c_str_lit(name),
                    ctx
                ));
                self.check_exc();
                t
            }
            Expr::Unary { op, expr, line } => {
                let v = self.expr(expr, *line);
                let t = self.temp();
                let ctx = self.errctx(*line);
                match op {
                    UnOp::Neg => {
                        self.emit(&format!("NvVal {} = nv_neg({}, {});", t, v, ctx));
                        self.check_exc();
                    }
                    UnOp::Not => {
                        self.emit(&format!("NvVal {} = nv_not({});", t, v));
                    }
                    UnOp::BitNot => {
                        self.emit(&format!("NvVal {} = nv_bitnot({}, {});", t, v, ctx));
                        self.check_exc();
                    }
                }
                t
            }
            Expr::Binary {
                op,
                left,
                right,
                line,
            } => self.emit_binary(*op, left, right, *line),
            Expr::OptIndex {
                target,
                index,
                line,
            } => {
                let tv = self.expr(target, *line);
                let tvn = self.temp();
                let res = self.temp();
                let ctx = self.errctx(*line);
                self.emit(&format!("NvVal {} = {};", tvn, tv));
                self.emit(&format!("NvVal {} = nv_nil();", res));
                self.emit(&format!("if ({}.tag != NV_NIL) {{", tvn));
                let iv = self.expr(index, *line);
                self.emit(&format!("{} = nv_get_index({}, {}, {});", res, tvn, iv, ctx));
                self.check_exc();
                self.emit("}");
                res
            }
            Expr::Ternary {
                cond,
                then_expr,
                else_expr,
                line,
            } => {
                let c = self.expr(cond, *line);
                let t = self.temp();
                self.emit(&format!("NvVal {} = nv_nil();", t));
                self.emit(&format!("if (nv_truthy({})) {{", c));
                let a = self.expr(then_expr, *line);
                self.emit(&format!("{} = {};", t, a));
                self.emit("} else {");
                let b = self.expr(else_expr, *line);
                self.emit(&format!("{} = {};", t, b));
                self.emit("}");
                t
            }
            Expr::Call { callee, args, line } => self.expr_call(callee, args, *line, fb),
            Expr::MethodCall {
                target,
                method,
                args,
                line,
            } => self.expr_method_call(target, method, args, *line, fb),
            Expr::Index {
                target,
                index,
                line,
            } => {
                let tg = self.expr(target, fb);
                let ix = self.expr(index, fb);
                let t = self.temp();
                let ctx = self.errctx(*line);
                self.emit(&format!("NvVal {} = nv_get_index({}, {}, {});", t, tg, ix, ctx));
                self.check_exc();
                t
            }
            Expr::Array(items) => {
                let mut temps = Vec::new();
                for it in items {
                    temps.push(self.expr(it, fb));
                }
                let t = self.temp();
                if temps.is_empty() {
                    self.emit(&format!("NvVal {} = nv_array_from(0, NULL);", t));
                } else {
                    self.emit(&format!(
                        "NvVal {} = nv_array_from({}, (NvVal[]){{{}}});",
                        t,
                        temps.len(),
                        temps.join(", ")
                    ));
                }
                t
            }
            Expr::Range(a, b) => {
                let va = self.expr(a, fb);
                let vb = self.expr(b, fb);
                let ctx = self.errctx(fb);
                // `a..=b` desugars to `a..(b + 1)` exactly like compiler.rs.
                let vend = if b.inclusive {
                    let t1 = self.temp();
                    self.emit(&format!("NvVal {} = nv_add({}, {}, {});", t1, vb, "nv_int(1LL)", ctx));
                    self.check_exc();
                    t1
                } else {
                    vb
                };
                let t = self.temp();
                self.emit(&format!("NvVal {} = nv_make_range({}, {}, {});", t, va, vend, ctx));
                self.check_exc();
                t
            }
            Expr::MapLit(pairs, line) => {
                // Mirrors compiler.rs: `{k: v, ...}` desugars to `map([k, v, ...])`.
                // When `map` is shadowed we keep that exact desugaring so the
                // observable behavior matches the VM; otherwise build directly.
                let mut temps = Vec::new();
                for (k, v) in pairs {
                    temps.push(self.expr(k, *line));
                    temps.push(self.expr(v, *line));
                }
                if self.globals_written.contains("map") {
                    let arr = if temps.is_empty() {
                        let t = self.temp();
                        self.emit(&format!("NvVal {} = nv_array_from(0, NULL);", t));
                        t
                    } else {
                        let t = self.temp();
                        self.emit(&format!(
                            "NvVal {} = nv_array_from({}, (NvVal[]){{{}}});",
                            t,
                            temps.len(),
                            temps.join(", ")
                        ));
                        t
                    };
                    // The VM does GetGlobal("map"), so a local shadow is ignored.
                    let f = self.temp();
                    self.emit(&format!("NvVal {} = g_map;", f));
                    return self.dynamic_call(&f, &[arr], *line);
                }
                let t = self.temp();
                self.emit(&format!("NvVal {} = nv_map_new();", t));
                for i in (0..temps.len()).step_by(2) {
                    self.emit(&format!(
                        "nv_map_set({}.u.m, {}, {});",
                        t, temps[i], temps[i + 1]
                    ));
                }
                t
            }
            Expr::FnLit { params, body, line } => self.emit_fn_lit(params, body, *line),
            Expr::Match {
                scrutinee,
                arms,
                line,
            } => self.emit_match(scrutinee, arms, *line),
        }
    }

    /// A lambda: one C function per literal plus a closure value carrying the
    /// captured locals, snapshotted at creation (mirrors MakeClosure).
    fn emit_fn_lit(&mut self, params: &[String], body: &[Stmt], line: usize) -> String {
        if params.len() > 255 {
            if self.unsupported.is_none() {
                self.unsupported = Some(format!("line {}: closure has too many parameters", line));
            }
            return "nv_nil()".to_string();
        }
        let caps = self.collect_captures(params);
        if caps.len() > 255 {
            if self.unsupported.is_none() {
                self.unsupported =
                    Some(format!("line {}: closure captures too many variables", line));
            }
            return "nv_nil()".to_string();
        }
        let id = self.closures.len();
        let name = format!("<closure@{}>", line);
        self.closures.push(ClosureInfo {
            name,
            arity: params.len(),
            ncap: caps.len(),
            body: String::new(),
        });
        let body_src = self.gen_closure_body(params, &caps, body, line);
        self.closures[id].body = body_src;
        let t = self.temp();
        if caps.is_empty() {
            self.emit(&format!("NvVal {} = nv_make_closure(&nvc_{}, 0, NULL);", t, id));
        } else {
            let exprs: Vec<String> = caps.iter().map(|(_, c)| c.clone()).collect();
            self.emit(&format!(
                "NvVal {} = nv_make_closure(&nvc_{}, {}, (NvVal[]){{{}}});",
                t,
                id,
                caps.len(),
                exprs.join(", ")
            ));
        }
        t
    }

    fn gen_closure_body(
        &mut self,
        params: &[String],
        caps: &[(String, String)],
        body: &[Stmt],
        line: usize,
    ) -> String {
        let saved_out = std::mem::take(&mut self.out);
        let saved_chunk = std::mem::replace(&mut self.chunk, format!("<closure@{}>", line));
        let saved_in_fn = std::mem::replace(&mut self.in_function, true);
        let saved_in_lambda = std::mem::replace(&mut self.in_lambda, true);
        let saved_scopes = std::mem::take(&mut self.scopes);
        let saved_catch = std::mem::take(&mut self.catch_labels);
        let saved_fin = std::mem::take(&mut self.finally_stack);
        let saved_loops = std::mem::take(&mut self.loop_try_depths);
        let saved_loop_labels = std::mem::take(&mut self.loop_labels);

        self.scopes = vec![HashMap::new()];
        for (i, p) in params.iter().enumerate() {
            self.var += 1;
            let cname = format!("v_{}_{}", p, self.var);
            self.scopes.last_mut().unwrap().insert(p.clone(), cname.clone());
            self.emit(&format!("NvVal {} = argv[{}];", cname, i));
        }
        for (i, (name, _)) in caps.iter().enumerate() {
            self.var += 1;
            let cname = format!("v_{}_{}", name, self.var);
            self.scopes.last_mut().unwrap().insert(name.clone(), cname.clone());
            self.emit(&format!("NvVal {} = caps[{}];", cname, i));
        }
        // The trailing expression of a lambda body is its return value
        // (mirrors compile_lambda_body in compiler.rs).
        if let Some((last, rest)) = body.split_last() {
            self.stmts(rest);
            match last {
                Stmt::ExprStmt { expr, line } => {
                    let v = self.expr(expr, *line);
                    self.emit(&format!("return {};", v));
                }
                other => {
                    self.stmt(other);
                    self.emit("return nv_nil();");
                }
            }
        } else {
            self.emit("return nv_nil();");
        }
        let body_src = std::mem::take(&mut self.out);

        self.out = saved_out;
        self.chunk = saved_chunk;
        self.in_function = saved_in_fn;
        self.in_lambda = saved_in_lambda;
        self.scopes = saved_scopes;
        self.catch_labels = saved_catch;
        self.finally_stack = saved_fin;
        self.loop_try_depths = saved_loops;
        self.loop_labels = saved_loop_labels;
        body_src
    }

    /// Match expression: scrutinee once into a temp, patterns are == tests in
    /// order, `_` matches anything, a bare identifier pattern binds the
    /// matched value for the arm's guard and body, guards run after a pattern
    /// match, block arms run their statements and yield their trailing
    /// expression, and a match with no wildcard/binding arm asserts when
    /// nothing matched (compiler.rs).
    fn emit_match(&mut self, scrutinee: &Expr, arms: &[ast::MatchArm], line: usize) -> String {
        let sv = self.expr(scrutinee, line);
        let st = self.temp();
        self.emit(&format!("NvVal {} = {};", st, sv));
        let rt = self.temp();
        self.emit(&format!("NvVal {} = nv_nil();", rt));
        self.tmp += 1; // reserve a unique id even when no temps are emitted
        let base = self.tmp;
        let end = format!("Lmatch_end_{}", base);
        let mut exhaustive = false;
        for (ai, arm) in arms.iter().enumerate() {
            if arm.is_catch_all() {
                exhaustive = true;
            }
            let names = arm.binding_names().unwrap_or_default();
            let check = format!("Lmatch_check_{}_{}", base, ai);
            let arm_l = format!("Lmatch_arm_{}_{}", base, ai);
            self.emit(&format!("{}: ;", check));
            let mut always = false;
            for p in &arm.patterns {
                if ast::pattern_is_catch_all(p) {
                    // Wildcard or binding: every value matches, so the
                    // remaining alternatives are unreachable.
                    self.emit(&format!("goto {};", arm_l));
                    always = true;
                    break;
                }
                match p {
                    // Range patterns test the bounds (`x >= a`, then `x < b`
                    // or `x <= b`) instead of comparing against a range value,
                    // mirroring compiler.rs. The end bound is only evaluated
                    // when the lower bound matched (the VM short-circuits).
                    Expr::Range(start, end) => {
                        let a = self.expr(start, line);
                        let ge = self.temp();
                        let ctx = self.errctx(line);
                        self.emit(&format!("NvVal {} = nv_ge({}, {}, {});", ge, st, a, ctx));
                        self.check_exc();
                        self.emit(&format!("if (nv_truthy({})) {{", ge));
                        let b = self.expr(&end.expr, line);
                        let ct = self.temp();
                        let f = if end.inclusive { "nv_le" } else { "nv_lt" };
                        let ctx = self.errctx(line);
                        self.emit(&format!("NvVal {} = {}({}, {}, {});", ct, f, st, b, ctx));
                        self.check_exc();
                        self.emit(&format!("if (nv_truthy({})) goto {};", ct, arm_l));
                        self.emit("}");
                    }
                    _ => {
                        let pv = self.expr(p, line);
                        self.emit(&format!(
                            "if (nv_truthy(nv_eqv({}, {}))) goto {};",
                            st, pv, arm_l
                        ));
                    }
                }
            }
            if !arm.patterns.is_empty() && !always {
                self.emit(&format!("goto Lmatch_check_{}_{};", base, ai + 1));
            }
            self.emit(&format!("{}: ;", arm_l));
            // Arm bindings shadow outer names for the guard and the body.
            self.scopes.push(HashMap::new());
            for n in &names {
                self.var += 1;
                let cname = format!("v_{}_{}", n, self.var);
                self.scopes
                    .last_mut()
                    .unwrap()
                    .insert(n.clone(), cname.clone());
                self.emit(&format!("NvVal {} = {};", cname, st));
            }
            if let Some(g) = &arm.guard {
                let gv = self.expr(g, line);
                self.emit(&format!(
                    "if (!nv_truthy({})) goto Lmatch_check_{}_{};",
                    gv,
                    base,
                    ai + 1
                ));
            }
            match &arm.block {
                Some(stmts) => {
                    // The arm body is evaluated in the same scope as the block's
                    // statements, so `let` bindings inside the block are visible
                    // to the trailing expression (mirrors compiler.rs).
                    self.emit("{");
                    self.scopes.push(HashMap::new());
                    self.stmts(stmts);
                    let bv = self.expr(&arm.body, line);
                    self.emit(&format!("{} = {};", rt, bv));
                    self.scopes.pop();
                    self.emit("}");
                }
                None => {
                    let bv = self.expr(&arm.body, line);
                    self.emit(&format!("{} = {};", rt, bv));
                }
            }
            self.emit(&format!("goto {};", end));
            self.scopes.pop();
        }
        self.emit(&format!("Lmatch_check_{}_{}: ;", base, arms.len()));
        if !exhaustive {
            // Compile-time warning (not an error); the runtime assert below
            // still guards the no-match case (mirrors compiler.rs).
            eprintln!(
                "warning: line {}: non-exhaustive match: no wildcard or binding arm",
                line
            );
            let msg = "no matching arm in match";
            let r = self.named_call(
                "assert",
                &[
                    "nv_bool(0)".to_string(),
                    format!("nv_str_lit({}, {})", c_str_lit(msg), msg.len()),
                ],
                line,
            );
            self.emit(&format!("(void){};", r));
        }
        self.emit(&format!("{}: ;", end));
        rt
    }

    fn emit_binary(&mut self, op: BinOp, left: &Expr, right: &Expr, line: usize) -> String {
        let ctx = self.errctx(line);
        match op {
            BinOp::And => {
                let l = self.expr(left, line);
                let t = self.temp();
                self.emit(&format!("NvVal {} = nv_bool(0);", t));
                self.emit(&format!("if (nv_truthy({})) {{", l));
                let r = self.expr(right, line);
                self.emit(&format!("{} = {};", t, r));
                self.emit("}");
                t
            }
            BinOp::Or => {
                let l = self.expr(left, line);
                let t = self.temp();
                self.emit(&format!("NvVal {} = nv_bool(1);", t));
                self.emit(&format!("if (!nv_truthy({})) {{", l));
                let r = self.expr(right, line);
                self.emit(&format!("{} = {};", t, r));
                self.emit("}");
                t
            }
            BinOp::Coalesce => {
                let l = self.expr(left, line);
                let t = self.temp();
                self.emit(&format!("NvVal {} = {};", t, l));
                self.emit(&format!("if ({}.tag == NV_NIL) {{", t));
                let r = self.expr(right, line);
                self.emit(&format!("{} = {};", t, r));
                self.emit("}");
                t
            }
            BinOp::Pow => {
                // desugars to a call of the global `pow` (mirrors compiler.rs)
                let a = self.expr(left, line);
                let b = self.expr(right, line);
                self.named_call("pow", &[a, b], line)
            }
            _ => {
                let l = self.expr(left, line);
                let r = self.expr(right, line);
                let t = self.temp();
                let f = match op {
                    BinOp::Add => "nv_add",
                    BinOp::Sub => "nv_sub",
                    BinOp::Mul => "nv_mul",
                    BinOp::Div => "nv_div",
                    BinOp::Mod => "nv_mod",
                    BinOp::Eq => {
                        self.emit(&format!("NvVal {} = nv_eqv({}, {});", t, l, r));
                        return t;
                    }
                    BinOp::Ne => {
                        self.emit(&format!("NvVal {} = nv_nev({}, {});", t, l, r));
                        return t;
                    }
                    BinOp::Lt => "nv_lt",
                    BinOp::Le => "nv_le",
                    BinOp::Gt => "nv_gt",
                    BinOp::Ge => "nv_ge",
                    BinOp::BitAnd => "nv_bitand",
                    BinOp::BitOr => "nv_bitor",
                    BinOp::BitXor => "nv_bitxor",
                    BinOp::Shl => "nv_shl",
                    BinOp::Shr => "nv_shr",
                    _ => "nv_add",
                };
                self.emit(&format!("NvVal {} = {}({}, {}, {});", t, f, l, r, ctx));
                self.check_exc();
                t
            }
        }
    }

    /// Call a global name whose args are already evaluated into temps.
    fn named_call(&mut self, name: &str, temps: &[String], line: usize) -> String {
        if self.globals_written.contains(name) {
            let tc = self.temp();
            let ctx = self.errctx(line);
            self.emit(&format!(
                "NvVal {} = nv_global_get(g_{}, g_{}_def, {}, {});",
                tc,
                name,
                name,
                c_str_lit(name),
                ctx
            ));
            self.check_exc();
            return self.dynamic_call(&tc, temps, line);
        }
        if let Some(&idx) = self.fn_index.get(name) {
            return self.emit_fn_call(idx, temps, line);
        }
        if let Some(id) = builtin_id(name) {
            return self.emit_builtin_call(name, id, temps, line);
        }
        let t = self.temp();
        let ctx = self.errctx(line);
        self.emit(&format!(
            "NvVal {} = nv_undefined({}, {});",
            t,
            c_str_lit(name),
            ctx
        ));
        t
    }

    fn args_array(temps: &[String]) -> String {
        if temps.is_empty() {
            "NULL".to_string()
        } else {
            format!("(NvVal[]){{{}}}", temps.join(", "))
        }
    }

    fn emit_fn_call(&mut self, idx: usize, temps: &[String], line: usize) -> String {
        let name = self.fns[idx].name.clone();
        let arity = self.fns[idx].params.len();
        let t = self.temp();
        let ctx = self.errctx(line);
        if temps.len() != arity {
            self.emit(&format!(
                "nv_arity_error({}, {}, {}, {});",
                c_str_lit(&name),
                arity,
                temps.len(),
                ctx
            ));
            self.emit(&format!("NvVal {} = nv_nil();", t));
        } else {
            self.emit(&format!(
                "NvVal {} = nova_fn_{}({});",
                t,
                name,
                temps.join(", ")
            ));
        }
        self.check_exc();
        t
    }

    fn emit_builtin_call(&mut self, name: &str, id: u8, temps: &[String], line: usize) -> String {
        let _ = id;
        let t = self.temp();
        let ctx = self.errctx(line);
        self.emit(&format!(
            "NvVal {} = nv_bi_{}({}, {}, {});",
            t,
            name,
            temps.len(),
            Self::args_array(temps),
            ctx
        ));
        self.check_exc();
        t
    }

    fn dynamic_call(&mut self, callee_temp: &str, temps: &[String], line: usize) -> String {
        let t = self.temp();
        let ctx = self.errctx(line);
        self.emit(&format!(
            "NvVal {} = nv_call_val({}, {}, {}, {});",
            t,
            callee_temp,
            temps.len(),
            Self::args_array(temps),
            ctx
        ));
        self.check_exc();
        t
    }

    fn expr_method_call(
        &mut self,
        target: &Expr,
        method: &str,
        args: &[Expr],
        line: usize,
        fb: usize,
    ) -> String {
        let tg = self.expr(target, fb);
        let arg_temps: Vec<String> = args.iter().map(|a| self.expr(a, fb)).collect();
        let has_m = self.temp();
        let mf = self.temp();
        let res = self.temp();
        let ctx = self.errctx(line);
        self.emit(&format!("int {} = 0; NvVal {} = nv_nil(); NvVal {} = nv_nil();", has_m, mf, res));
        self.emit(&format!(
            "if ({}.tag == NV_MAP) {{ {} = nv_map_get({}.u.m, nv_str_lit({}, {}), &{}); }}",
            tg,
            mf,
            tg,
            c_str_lit(method),
            method.len(),
            has_m
        ));
        self.emit(&format!("if ({}) {{", has_m));
        self.emit(&format!(
            "{} = nv_call_val({}, {}, {}, {});",
            res,
            mf,
            arg_temps.len(),
            Self::args_array(&arg_temps),
            ctx
        ));
        self.check_exc();
        self.emit("} else {");
        let mut ufcs_temps = Vec::with_capacity(arg_temps.len() + 1);
        ufcs_temps.push(tg);
        ufcs_temps.extend(arg_temps);
        let ufcs_res = if let Some(cname) = self.resolve(method) {
            let tc = self.temp();
            self.emit(&format!("NvVal {} = {};", tc, cname));
            self.dynamic_call(&tc, &ufcs_temps, line)
        } else if self.globals_written.contains(method) {
            let tc = self.temp();
            self.emit(&format!(
                "NvVal {} = nv_global_get(g_{}, g_{}_def, {}, {});",
                tc,
                method,
                method,
                c_str_lit(method),
                ctx
            ));
            self.check_exc();
            self.dynamic_call(&tc, &ufcs_temps, line)
        } else if let Some(&idx) = self.fn_index.get(method) {
            self.emit_fn_call(idx, &ufcs_temps, line)
        } else if let Some(id) = builtin_id(method) {
            self.emit_builtin_call(method, id, &ufcs_temps, line)
        } else {
            let t = self.temp();
            self.emit(&format!(
                "NvVal {} = nv_undefined({}, {});",
                t,
                c_str_lit(method),
                ctx
            ));
            self.check_exc();
            t
        };
        self.emit(&format!("{} = {};", res, ufcs_res));
        self.emit("}");
        res
    }

    fn expr_call(&mut self, callee: &Expr, args: &[Expr], line: usize, fb: usize) -> String {
        if let Expr::Var(name) = callee {
            // Higher-order desugaring: map/filter/for_each/reduce become inline
            // loops unless the name is a local (mirrors compiler.rs).
            if self.resolve(name).is_none() {
                if let Some(kind) = hof_kind(name) {
                    match kind {
                        Hof::Map => {
                            if args.len() == 2 {
                                return self.emit_hof(kind, args, line);
                            }
                        }
                        Hof::Reduce => {
                            if args.len() == 2 || args.len() == 3 {
                                return self.emit_hof(kind, args, line);
                            }
                            if self.unsupported.is_none() {
                                self.unsupported = Some(format!(
                                    "line {}: reduce expects 2 or 3 arguments (iter, [init,] fn)",
                                    line
                                ));
                            }
                        }
                        _ => {
                            if args.len() != 2 {
                                if self.unsupported.is_none() {
                                    self.unsupported = Some(format!(
                                        "line {}: {} expects 2 arguments (iter, fn)",
                                        line, name
                                    ));
                                }
                            } else {
                                return self.emit_hof(kind, args, line);
                            }
                        }
                    }
                }
            }
            if let Some(cname) = self.resolve(name) {
                let tc = self.temp();
                self.emit(&format!("NvVal {} = {};", tc, cname));
                let temps: Vec<String> = args.iter().map(|a| self.expr(a, fb)).collect();
                return self.dynamic_call(&tc, &temps, line);
            }
            if self.globals_written.contains(name) {
                let tc = self.temp();
                let ctx = self.errctx(line);
                self.emit(&format!(
                    "NvVal {} = nv_global_get(g_{}, g_{}_def, {}, {});",
                    tc,
                    name,
                    name,
                    c_str_lit(name),
                    ctx
                ));
                self.check_exc();
                let temps: Vec<String> = args.iter().map(|a| self.expr(a, fb)).collect();
                return self.dynamic_call(&tc, &temps, line);
            }
            if let Some(&idx) = self.fn_index.get(name) {
                let temps: Vec<String> = args.iter().map(|a| self.expr(a, fb)).collect();
                return self.emit_fn_call(idx, &temps, line);
            }
            if let Some(id) = builtin_id(name) {
                let temps: Vec<String> = args.iter().map(|a| self.expr(a, fb)).collect();
                return self.emit_builtin_call(name, id, &temps, line);
            }
            // undefined callee: VM errors on GetGlobal before evaluating args
            let t = self.temp();
            let ctx = self.errctx(line);
            self.emit(&format!(
                "NvVal {} = nv_undefined({}, {});",
                t,
                c_str_lit(name),
                ctx
            ));
            self.check_exc();
            return t;
        }
        let cv = self.expr(callee, fb);
        let tc = self.temp();
        self.emit(&format!("NvVal {} = {};", tc, cv));
        let temps: Vec<String> = args.iter().map(|a| self.expr(a, fb)).collect();
        self.dynamic_call(&tc, &temps, line)
    }

    /// Inline map/filter/for_each/reduce loop, mirroring emit_hof in
    /// compiler.rs (callback invoked through the ordinary dynamic call).
    fn emit_hof(&mut self, kind: Hof, args: &[Expr], line: usize) -> String {
        let ctx = self.errctx(line);
        let itv = self.temp();
        let it = self.expr(&args[0], line);
        self.emit(&format!("NvVal {} = {};", itv, it));
        let f_idx = if kind == Hof::Reduce && args.len() == 3 { 2 } else { 1 };
        let fv = self.temp();
        let f = self.expr(&args[f_idx], line);
        self.emit(&format!("NvVal {} = {};", fv, f));
        let iv = self.temp();
        self.emit(&format!("NvVal {} = nv_int(0);", iv));
        let accv = self.temp();
        let outv = self.temp();
        match kind {
            Hof::Map | Hof::Filter => {
                self.emit(&format!("NvVal {} = nv_array_from(0, NULL);", outv));
            }
            Hof::Reduce => {
                if args.len() == 3 {
                    let init = self.expr(&args[1], line);
                    self.emit(&format!("NvVal {} = {};", accv, init));
                } else {
                    // acc = it[0] when non-empty, else nil; start at 1 then.
                    self.emit(&format!("NvVal {} = nv_nil();", accv));
                    let len0 = self.temp();
                    self.emit(&format!("long long {} = nv_iter_len({}, {});", len0, itv, ctx));
                    self.check_exc();
                    self.emit(&format!("if ({} > 0) {{", len0));
                    self.emit(&format!("{} = nv_iter_get({}, 0, {});", accv, itv, ctx));
                    self.check_exc();
                    self.emit(&format!("{} = nv_int(1);", iv));
                    self.emit("}");
                }
            }
            Hof::ForEach => {}
        }
        self.emit("{");
        self.emit("for (;;) {");
        let lenv = self.temp();
        self.emit(&format!("long long {} = nv_iter_len({}, {});", lenv, itv, ctx));
        self.check_exc();
        self.emit(&format!("if ({}.u.i >= {}) break;", iv, lenv));
        let el = self.temp();
        self.emit(&format!("NvVal {} = nv_iter_get({}, {}.u.i, {});", el, itv, iv, ctx));
        self.check_exc();
        match kind {
            Hof::Map => {
                let r = self.dynamic_call(&fv, &[el], line);
                self.named_call("push", &[outv.clone(), r], line);
            }
            Hof::Filter => {
                let c = self.dynamic_call(&fv, &[el.clone()], line);
                self.emit(&format!("if (nv_truthy({})) {{", c));
                self.named_call("push", &[outv.clone(), el], line);
                self.emit("}");
            }
            Hof::ForEach => {
                self.dynamic_call(&fv, &[el], line);
            }
            Hof::Reduce => {
                let r = self.dynamic_call(&fv, &[accv.clone(), el], line);
                self.emit(&format!("{} = {};", accv, r));
            }
        }
        self.emit(&format!("{} = nv_int(nv_wrap_add({}.u.i, 1));", iv, iv));
        self.emit("}");
        self.emit("}");
        match kind {
            Hof::Map | Hof::Filter => outv,
            Hof::Reduce => accv,
            Hof::ForEach => "nv_nil()".to_string(),
        }
    }

    // ----- statements -----

    /// Bind a destructuring pattern list (mirrors UnpackArray / UnpackMap).
    fn bind_pattern_parts(
        &mut self,
        val: &str,
        parts: &[ast::Pattern],
        keys: &[String],
        is_array: bool,
        ctx: &str,
    ) {
        if is_array {
            let t = self.temp();
            self.emit(&format!(
                "NvArr *{} = nv_unpack_array({}, {}, {});",
                t,
                val,
                parts.len(),
                ctx
            ));
            self.check_exc();
            for (i, q) in parts.iter().enumerate() {
                let elem = format!("{}->items[{}]", t, i);
                self.bind_pattern(&elem, q, ctx);
            }
        } else {
            let mt = self.temp();
            self.emit(&format!("NvMap *{} = nv_unpack_map({}, {});", mt, val, ctx));
            self.check_exc();
            // The VM validates every key before binding anything.
            let mut vals: Vec<String> = Vec::new();
            for k in keys {
                let vt = self.temp();
                self.emit(&format!(
                    "NvVal {} = nv_unpack_map_key({}, {}, {});",
                    vt,
                    mt,
                    c_str_lit(k),
                    ctx
                ));
                self.check_exc();
                vals.push(vt);
            }
            for (i, q) in parts.iter().enumerate() {
                let v = vals[i].clone();
                self.bind_pattern(&v, q, ctx);
            }
        }
    }

    fn bind_pattern(&mut self, val: &str, pat: &ast::Pattern, ctx: &str) {
        match pat {
            ast::Pattern::Name(name) => {
                if self.in_function {
                    self.var += 1;
                    let cname = format!("v_{}_{}", name, self.var);
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .insert(name.clone(), cname.clone());
                    self.emit(&format!("NvVal {} = {};", cname, val));
                } else {
                    self.emit(&format!("g_{} = {}; g_{}_def = 1;", name, val, name));
                }
            }
            ast::Pattern::Array(parts) => self.bind_pattern_parts(val, parts, &[], true, ctx),
            ast::Pattern::Map(entries) => {
                let keys: Vec<String> = entries.iter().map(|(k, _)| k.clone()).collect();
                let pats: Vec<ast::Pattern> = entries.iter().map(|(_, q)| q.clone()).collect();
                self.bind_pattern_parts(val, &pats, &keys, false, ctx);
            }
        }
    }

    fn block(&mut self, stmts: &[Stmt]) {
        self.scopes.push(HashMap::new());
        self.stmts(stmts);
        self.scopes.pop();
    }

    fn stmts(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            self.stmt(s);
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Import { .. } => {
                if self.unsupported.is_none() {
                    self.unsupported = Some(
                        "cc: import statements must be expanded before C codegen".to_string(),
                    );
                }
            }
            Stmt::Let {
                name,
                init,
                line,
                kind,
                ..
            } => {
                match kind {
                    ast::LetKind::Plain | ast::LetKind::Const => {
                        let v = self.expr(init, *line);
                        if self.in_function {
                            self.var += 1;
                            let cname = format!("v_{}_{}", name, self.var);
                            self.scopes.last_mut().unwrap().insert(name.clone(), cname.clone());
                            self.emit(&format!("NvVal {} = {};", cname, v));
                        } else {
                            self.emit(&format!("g_{} = {}; g_{}_def = 1;", name, v, name));
                        }
                    }
                    ast::LetKind::Array(pl) => {
                        let v = self.expr(init, *line);
                        let t = self.temp();
                        self.emit(&format!("NvVal {} = {};", t, v));
                        let ctx = self.errctx(*line);
                        self.bind_pattern_parts(&t, pl.parts(), pl.keys(), true, &ctx);
                    }
                    ast::LetKind::Map(pl) => {
                        let v = self.expr(init, *line);
                        let t = self.temp();
                        self.emit(&format!("NvVal {} = {};", t, v));
                        let ctx = self.errctx(*line);
                        self.bind_pattern_parts(&t, pl.parts(), pl.keys(), false, &ctx);
                    }
                }
            }
            Stmt::Fn { line, .. } => {
                if self.in_lambda && self.unsupported.is_none() {
                    self.unsupported = Some(format!(
                        "line {}: named functions are not allowed inside closures; use `let f = fn(...) {{ ... }}`",
                        line
                    ));
                }
                // Top-level functions are hoisted and emitted separately.
            }
            Stmt::If {
                cond,
                then,
                els,
                line,
            } => {
                let c = self.expr(cond, *line);
                self.emit(&format!("if (nv_truthy({})) {{", c));
                self.block(then);
                if let Some(e) = els {
                    self.emit("} else {");
                    self.block(e);
                }
                self.emit("}");
            }
            Stmt::While {
                cond, body, line, label,
            } => {
                let lid = self.tmp;
                self.tmp += 1;
                let brk = format!("Lbrk_{}", lid);
                let cnt = format!("Lcnt_{}", lid);
                self.emit("for (;;) {");
                let c = self.expr(cond, *line);
                self.emit(&format!("if (!nv_truthy({})) break;", c));
                self.loop_try_depths.push(self.catch_labels.len());
                self.loop_labels.push((label.clone(), brk.clone(), cnt.clone(), self.catch_labels.len()));
                self.block(body);
                self.loop_labels.pop();
                self.loop_try_depths.pop();
                self.emit(&format!("{}: ;", cnt));
                self.emit("}");
                self.emit(&format!("{}: ;", brk));
            }
            Stmt::DoWhile {
                body, cond, line, label,
            } => {
                let lid = self.tmp;
                self.tmp += 1;
                let brk = format!("Lbrk_{}", lid);
                let cnt = format!("Lcnt_{}", lid);
                self.emit("for (;;) {");
                self.loop_try_depths.push(self.catch_labels.len());
                self.loop_labels.push((label.clone(), brk.clone(), cnt.clone(), self.catch_labels.len()));
                self.block(body);
                self.loop_labels.pop();
                self.loop_try_depths.pop();
                self.emit(&format!("{}: ;", cnt));
                let c = self.expr(cond, *line);
                self.emit(&format!("if (!nv_truthy({})) break;", c));
                self.emit("}");
                self.emit(&format!("{}: ;", brk));
            }
            Stmt::For {
                index,
                var,
                iter,
                body,
                line,
                label,
            } => {
                let it = self.expr(iter, *line);
                let itv = self.temp();
                self.emit(&format!("NvVal {} = {};", itv, it));
                let idx = self.temp();
                let lenv = self.temp();
                let ctx = self.errctx(*line);
                let lid = self.tmp;
                self.tmp += 1;
                let brk = format!("Lbrk_{}", lid);
                let cnt = format!("Lcnt_{}", lid);
                self.emit("{");
                // The VM hoists the iteration length when the loop starts.
                self.emit(&format!(
                    "long long {} = nv_iter_len({}, {});",
                    lenv, itv, ctx
                ));
                self.check_exc();
                self.emit(&format!(
                    "for (long long {} = 0; {} < {}; {}++) {{",
                    idx, idx, lenv, idx
                ));
                self.var += 1;
                let cname = format!("v_{}_{}", var, self.var);
                self.emit(&format!(
                    "NvVal {} = nv_iter_get({}, {}, {});",
                    cname, itv, idx, ctx
                ));
                self.check_exc();
                self.scopes.push(HashMap::new());
                self.scopes.last_mut().unwrap().insert(var.clone(), cname);
                if let Some(ix) = index {
                    self.var += 1;
                    let iname = format!("v_{}_{}", ix, self.var);
                    self.emit(&format!("NvVal {} = nv_int({});", iname, idx));
                    self.scopes.last_mut().unwrap().insert(ix.clone(), iname);
                }
                self.loop_try_depths.push(self.catch_labels.len());
                self.loop_labels.push((label.clone(), brk.clone(), cnt.clone(), self.catch_labels.len()));
                self.block(body);
                self.loop_labels.pop();
                self.loop_try_depths.pop();
                self.emit(&format!("{}: ;", cnt));
                self.scopes.pop();
                self.emit("}");
                self.emit("}");
                self.emit(&format!("{}: ;", brk));
            }
            Stmt::Return { value, line } => {
                let v = match value {
                    Some(v) => Some(self.expr(v, *line)),
                    None => None,
                };
                self.emit_unwind_to(0);
                match v {
                    Some(t) => self.emit(&format!("return {};", t)),
                    None => self.emit("return nv_nil();"),
                }
            }
            Stmt::Break { label, .. } => {
                if let Some(l) = label {
                    let mut target: Option<(String, usize)> = None;
                    for info in self.loop_labels.iter().rev() {
                        if info.0.as_deref() == Some(l.as_str()) {
                            target = Some((info.1.clone(), info.3));
                            break;
                        }
                    }
                    if let Some((dest, depth)) = target {
                        self.emit_unwind_to(depth);
                        self.emit(&format!("goto {};", dest));
                        return;
                    }
                }
                let depth = self.loop_try_depths.last().copied().unwrap_or(0);
                self.emit_unwind_to(depth);
                self.emit("break;");
            }
            Stmt::Continue { label, .. } => {
                if let Some(l) = label {
                    let mut target: Option<(String, usize)> = None;
                    for info in self.loop_labels.iter().rev() {
                        if info.0.as_deref() == Some(l.as_str()) {
                            target = Some((info.2.clone(), info.3));
                            break;
                        }
                    }
                    if let Some((dest, depth)) = target {
                        self.emit_unwind_to(depth);
                        self.emit(&format!("goto {};", dest));
                        return;
                    }
                }
                let depth = self.loop_try_depths.last().copied().unwrap_or(0);
                self.emit_unwind_to(depth);
                self.emit("continue;");
            }
            Stmt::Assign {
                target,
                op,
                value,
                line,
            } => self.emit_assign(target, *op, value, *line),
            Stmt::ExprStmt { expr, line } => {
                let v = self.expr(expr, *line);
                self.emit(&format!("(void){};", v));
            }
            Stmt::Throw { value, line } => {
                let v = self.expr(value, *line);
                let ctx = self.errctx(*line);
                self.emit(&format!("nv_throw_val({}, {});", v, ctx));
                self.check_exc();
            }
            Stmt::Try {
                body,
                catch_name,
                catch_body,
                finally_body,
                ..
            } => {
                self.tmp += 1;
                let base = self.tmp;
                let catch_l = format!("Lcatch_{}", base);
                let end_l = format!("Lend_{}", base);
                if let Some(fin) = finally_body {
                    let fin_err_l = format!("Lfinerr_{}", base);
                    let fin_end_l = format!("Lfinend_{}", base);
                    self.emit("nv_handler_depth++;");
                    self.catch_labels.push(fin_err_l.clone());
                    self.finally_stack.push((self.catch_labels.len(), fin.clone()));
                    self.emit("nv_handler_depth++;");
                    self.catch_labels.push(catch_l.clone());
                    self.block(body);
                    self.catch_labels.pop();
                    self.emit("nv_handler_depth--;");
                    self.emit(&format!("goto {};", end_l));
                    self.emit(&format!("{}: ;", catch_l));
                    self.emit("nv_handler_depth--;");
                    self.scopes.push(HashMap::new());
                    self.var += 1;
                    let cname = format!("v_{}_{}", catch_name, self.var);
                    self.emit(&format!("NvVal {} = nv_exc_val;", cname));
                    self.emit("nv_exc = 0;");
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .insert(catch_name.clone(), cname);
                    self.stmts(catch_body);
                    self.scopes.pop();
                    self.emit(&format!("{}: ;", end_l));
                    self.finally_stack.pop();
                    self.catch_labels.pop();
                    self.emit("nv_handler_depth--;");
                    self.block(fin);
                    self.emit(&format!("goto {};", fin_end_l));
                    self.emit(&format!("{}: ;", fin_err_l));
                    self.emit("nv_handler_depth--;");
                    let saved = self.temp();
                    self.emit(&format!("NvVal {} = nv_exc_val; nv_exc = 0;", saved));
                    self.block(fin);
                    self.emit(&format!("nv_exc_val = {}; nv_exc = 1;", saved));
                    self.check_exc();
                    self.emit(&format!("{}: ;", fin_end_l));
                } else {
                    self.emit("nv_handler_depth++;");
                    self.catch_labels.push(catch_l.clone());
                    self.block(body);
                    self.catch_labels.pop();
                    self.emit("nv_handler_depth--;");
                    self.emit(&format!("goto {};", end_l));
                    self.emit(&format!("{}: ;", catch_l));
                    self.emit("nv_handler_depth--;");
                    self.scopes.push(HashMap::new());
                    self.var += 1;
                    let cname = format!("v_{}_{}", catch_name, self.var);
                    self.emit(&format!("NvVal {} = nv_exc_val;", cname));
                    self.emit("nv_exc = 0;");
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .insert(catch_name.clone(), cname);
                    self.stmts(catch_body);
                    self.scopes.pop();
                    self.emit(&format!("{}: ;", end_l));
                }
            }
            Stmt::Block(b) => {
                self.emit("{");
                self.block(b);
                self.emit("}");
            }
        }
    }

    fn emit_unwind_to(&mut self, target_depth: usize) {
        let saved_catch = self.catch_labels.clone();
        let saved_fin = self.finally_stack.clone();
        while let Some((fin_depth, _)) = self.finally_stack.last() {
            if *fin_depth <= target_depth {
                break;
            }
            let (fd, fin_stmts) = self.finally_stack.pop().unwrap();
            let cur = self.catch_labels.len();
            let delta = cur.saturating_sub(fd - 1);
            if delta > 0 {
                self.emit(&format!("nv_handler_depth -= {};", delta));
            }
            self.catch_labels.truncate(fd - 1);
            self.block(&fin_stmts);
        }
        let rem = self.catch_labels.len().saturating_sub(target_depth);
        if rem > 0 {
            self.emit(&format!("nv_handler_depth -= {};", rem));
        }
        self.catch_labels = saved_catch;
        self.finally_stack = saved_fin;
    }

    fn emit_assign(&mut self, target: &AssignTarget, op: AssignOp, value: &Expr, line: usize) {
        let ctx = self.errctx(line);
        match target {
            AssignTarget::Var(name) => {
                let local = self.resolve(name);
                let is_global = local.is_none();
                let cname = match local {
                    Some(c) => c,
                    None => format!("g_{}", name),
                };
                match op {
                    AssignOp::Set => {
                        let v = self.expr(value, line);
                        self.emit(&format!("{} = {};", cname, v));
                        if is_global {
                            self.emit(&format!("g_{}_def = 1;", name));
                        }
                    }
                    AssignOp::Pow => {
                        // **= desugars to the pow builtin (mirrors compiler.rs)
                        let old = self.temp();
                        if is_global {
                            self.emit(&format!(
                                "NvVal {} = nv_global_get(g_{}, g_{}_def, {}, {});",
                                old,
                                name,
                                name,
                                c_str_lit(name),
                                ctx
                            ));
                            self.check_exc();
                        } else {
                            self.emit(&format!("NvVal {} = {};", old, cname));
                        }
                        let v = self.expr(value, line);
                        let r = self.emit_builtin_call("pow", 0, &[old, v], line);
                        self.emit(&format!("{} = {};", cname, r));
                        if is_global {
                            self.emit(&format!("g_{}_def = 1;", name));
                        }
                    }
                    _ => {
                        let old = self.temp();
                        if is_global {
                            self.emit(&format!(
                                "NvVal {} = nv_global_get(g_{}, g_{}_def, {}, {});",
                                old,
                                name,
                                name,
                                c_str_lit(name),
                                ctx
                            ));
                            self.check_exc();
                        } else {
                            self.emit(&format!("NvVal {} = {};", old, cname));
                        }
                        let v = self.expr(value, line);
                        let f = assign_op_fn(op);
                        self.emit(&format!("{} = {}({}, {}, {});", cname, f, old, v, ctx));
                        self.check_exc();
                        if is_global {
                            self.emit(&format!("g_{}_def = 1;", name));
                        }
                    }
                }
            }
            AssignTarget::Index { target, index } => {
                let tv = self.expr(target, line);
                let tvn = self.temp();
                self.emit(&format!("NvVal {} = {};", tvn, tv));
                let iv = self.expr(index, line);
                let ivn = self.temp();
                self.emit(&format!("NvVal {} = {};", ivn, iv));
                match op {
                    AssignOp::Set => {
                        let val = self.expr(value, line);
                        self.emit(&format!(
                            "nv_set_index({}, {}, {}, {});",
                            tvn, ivn, val, ctx
                        ));
                        self.check_exc();
                    }
                    AssignOp::Pow => {
                        let old = self.temp();
                        self.emit(&format!(
                            "NvVal {} = nv_get_index({}, {}, {});",
                            old, tvn, ivn, ctx
                        ));
                        self.check_exc();
                        let val = self.expr(value, line);
                        let r = self.emit_builtin_call("pow", 0, &[old, val], line);
                        self.emit(&format!(
                            "nv_set_index({}, {}, {}, {});",
                            tvn, ivn, r, ctx
                        ));
                        self.check_exc();
                    }
                    _ => {
                        let old = self.temp();
                        self.emit(&format!(
                            "NvVal {} = nv_get_index({}, {}, {});",
                            old, tvn, ivn, ctx
                        ));
                        self.check_exc();
                        let val = self.expr(value, line);
                        let f = assign_op_fn(op);
                        let nv = self.temp();
                        self.emit(&format!("NvVal {} = {}({}, {}, {});", nv, f, old, val, ctx));
                        self.check_exc();
                        self.emit(&format!(
                            "nv_set_index({}, {}, {}, {});",
                            tvn, ivn, nv, ctx
                        ));
                        self.check_exc();
                    }
                }
            }
        }
    }

    // ----- top-level sections -----

    /// Prototypes and descriptors for every lambda chunk.
    fn gen_closure_decls(&self) -> String {
        let mut s = String::new();
        for (id, c) in self.closures.iter().enumerate() {
            s.push_str(&format!(
                "NvVal nova_clo_{}(int argc, NvVal *argv, NvVal *caps, const char *chk, int line);\n",
                id
            ));
            s.push_str(&format!(
                "const NvClosureDef nvc_{} = {{ nova_clo_{}, {}, {}, {} }};\n",
                id,
                id,
                c_str_lit(&c.name),
                c.arity,
                c.ncap
            ));
        }
        s
    }

    /// Definitions of every lambda chunk.
    fn gen_closure_defs(&self) -> String {
        let mut s = String::new();
        for (id, c) in self.closures.iter().enumerate() {
            s.push_str(&format!(
                "NvVal nova_clo_{}(int argc, NvVal *argv, NvVal *caps, const char *chk, int line) {{\n",
                id
            ));
            s.push_str("    (void)argc; (void)argv; (void)caps; (void)chk; (void)line;\n");
            s.push_str(&c.body);
            s.push_str("}\n");
        }
        s
    }

    fn gen_prototypes(&mut self) {
        let lines: Vec<String> = self
            .fns
            .iter()
            .map(|f| {
                if f.params.is_empty() {
                    format!("NvVal nova_fn_{}(void);", f.name)
                } else {
                    let ps: Vec<&str> = f.params.iter().map(|_| "NvVal").collect();
                    format!("NvVal nova_fn_{}({});", f.name, ps.join(", "))
                }
            })
            .collect();
        for l in lines {
            self.emit(&l);
        }
    }

    fn gen_wrappers(&mut self) {
        let fns = self.fns.clone();
        for f in &fns {
            let arity = f.params.len();
            self.emit(&format!(
                "NvVal nova_wrap_{}(int argc, NvVal *argv, const char *chk, int line) {{",
                f.name
            ));
            self.emit(&format!(
                "    if (argc != {}) nv_errorf(chk, line, \"function '{}' expects {} argument(s), got %d\", argc);",
                arity, f.name, arity
            ));
            if arity == 0 {
                self.emit(&format!("    (void)argv; return nova_fn_{}();", f.name));
            } else {
                let args: Vec<String> = (0..arity).map(|i| format!("argv[{}]", i)).collect();
                self.emit(&format!(
                    "    return nova_fn_{}({});",
                    f.name,
                    args.join(", ")
                ));
            }
            self.emit("}");
            self.emit(&format!(
                "const NvFn nvf_{} = {{ nova_wrap_{}, \"{}\", {} }};",
                f.name, f.name, f.name, arity
            ));
        }
    }

    fn gen_function(&mut self, f: &FnInfo) {
        self.chunk = f.name.clone();
        self.in_function = true;
        self.in_lambda = false;
        self.catch_labels.clear();
        self.finally_stack.clear();
        self.loop_try_depths.clear();
        self.loop_labels.clear();
        self.scopes.clear();
        self.scopes.push(HashMap::new());
        let mut cparams = Vec::new();
        for p in &f.params {
            self.var += 1;
            let cname = format!("v_{}_{}", p, self.var);
            self.scopes
                .last_mut()
                .unwrap()
                .insert(p.clone(), cname.clone());
            cparams.push(format!("NvVal {}", cname));
        }
        if cparams.is_empty() {
            self.emit(&format!("NvVal nova_fn_{}(void) {{", f.name));
        } else {
            self.emit(&format!(
                "NvVal nova_fn_{}({}) {{",
                f.name,
                cparams.join(", ")
            ));
        }
        self.stmts(&f.body);
        self.emit("return nv_nil();");
        self.emit("}");
    }

    fn gen_main(&mut self, stmts: &[Stmt]) {
        self.chunk = "<main>".to_string();
        self.in_function = false;
        self.in_lambda = false;
        self.catch_labels.clear();
        self.finally_stack.clear();
        self.loop_try_depths.clear();
        self.scopes.clear();
        self.scopes.push(HashMap::new());
        self.emit("int main(int argc, char **argv) {");
        self.emit("    (void)argc; (void)argv;");
        self.emit("    nv_argc = argc; nv_argv = argv;");
        self.emit("#ifdef _WIN32");
        self.emit("    _setmode(_fileno(stdout), _O_BINARY);");
        self.emit("    _setmode(_fileno(stderr), _O_BINARY);");
        self.emit("#endif");
        self.emit("    setvbuf(stdout, NULL, _IOLBF, 0);");
        // Globals start out as the builtins they shadow (VM::new populates the
        // globals map with builtins before any program code runs), then named
        // functions overwrite them, then top-level code assigns the rest.
        let mut gnames: Vec<String> = self.globals_written.iter().cloned().collect();
        gnames.sort();
        for n in &gnames {
            if let Some(id) = builtin_id(n) {
                self.emit(&format!("    g_{} = nv_val_builtin({}); g_{}_def = 1;", n, id, n));
            }
        }
        let fns = self.fns.clone();
        for f in &fns {
            if self.globals_written.contains(&f.name) {
                self.emit(&format!("    g_{} = nv_val_fn(&nvf_{}); g_{}_def = 1;", f.name, f.name, f.name));
            }
        }
        self.stmts(stmts);
        self.emit("    return 0;");
        self.emit("}");
    }
}

fn assign_op_fn(op: AssignOp) -> &'static str {
    match op {
        AssignOp::Add => "nv_add",
        AssignOp::Sub => "nv_sub",
        AssignOp::Mul => "nv_mul",
        AssignOp::Div => "nv_div",
        AssignOp::Mod => "nv_mod",
        AssignOp::BitAnd => "nv_bitand",
        AssignOp::BitOr => "nv_bitor",
        AssignOp::BitXor => "nv_bitxor",
        AssignOp::Shl => "nv_shl",
        AssignOp::Shr => "nv_shr",
        AssignOp::Set => "nv_add",
        AssignOp::Pow => unreachable!("pow assign is emitted via the pow builtin"),
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Transpile a Nova program (AST) into a single self-contained C99 source file.
pub fn compile_to_c(stmts: &[ast::Stmt], source_name: &str) -> Result<String, String> {
    // 1. Hoist functions (same rules as compiler.rs).
    let mut fns: Vec<FnInfo> = Vec::new();
    collect_fns(stmts, &mut fns)?;

    // 2. Compile-time validation identical to compiler.rs.
    let mut err: Option<String> = None;
    validate_stmts(stmts, false, 0, &mut err);
    for f in &fns {
        validate_stmts(&f.body, true, 0, &mut err);
    }
    if let Some(e) = err {
        return Err(e);
    }

    // 3. Which names are written as globals?
    let mut globals_written: HashSet<String> = HashSet::new();
    analyze_stmts(stmts, false, &mut vec![HashSet::new()], &mut globals_written);
    for f in &fns {
        let base: HashSet<String> = f.params.iter().cloned().collect();
        let mut scopes = vec![base];
        analyze_stmts(&f.body, true, &mut scopes, &mut globals_written);
    }

    let mut fn_index: HashMap<String, usize> = HashMap::new();
    for (i, f) in fns.iter().enumerate() {
        fn_index.insert(f.name.clone(), i);
    }

    // 4. Emit C.
    let mut cg = Cg {
        out: String::new(),
        tmp: 0,
        var: 0,
        chunk: "<main>".to_string(),
        in_function: false,
        in_lambda: false,
        scopes: Vec::new(),
        fns: fns.clone(),
        fn_index,
        globals_written: globals_written.clone(),
        unsupported: None,
        catch_labels: Vec::new(),
        finally_stack: Vec::new(),
        loop_try_depths: Vec::new(),
        loop_labels: Vec::new(),
        closures: Vec::new(),
    };

    let mut src_comment: String = source_name
        .replace("*/", "* /")
        .replace('\n', " ")
        .replace('\r', " ");
    src_comment.truncate(200.min(src_comment.len()));
    cg.emit(&format!("/* Generated by nova C backend from {} */", src_comment));
    cg.out.push_str(&PRELUDE.replace("@NV_VERSION@", env!("CARGO_PKG_VERSION")));
    cg.out.push('\n');

    // C globals: every name that is written as a global (plus fn-valued ones).
    let mut gnames: Vec<String> = globals_written.iter().cloned().collect();
    gnames.sort();
    for n in &gnames {
        cg.emit(&format!("NvVal g_{};", n));
        cg.emit(&format!("int g_{}_def;", n));
    }
    cg.emit("");

    // Prototypes for user functions, then wrappers + descriptors.
    cg.gen_prototypes();
    cg.emit("");
    cg.gen_wrappers();
    cg.emit("");

    // Function and closure bodies go into their own buffers: closure
    // descriptors are discovered while emitting them and must be declared
    // before every creation site.
    let head = std::mem::take(&mut cg.out);
    let mut fn_defs = String::new();
    let fns_snapshot = fns.clone();
    for f in &fns_snapshot {
        cg.out.clear();
        cg.gen_function(f);
        fn_defs.push_str(&cg.out);
        fn_defs.push('\n');
    }
    cg.out.clear();
    cg.gen_main(stmts);
    let main_src = std::mem::take(&mut cg.out);

    if let Some(e) = cg.unsupported {
        return Err(e);
    }

    let mut out = head;
    out.push_str(&cg.gen_closure_decls());
    out.push('\n');
    out.push_str(&fn_defs);
    out.push_str(&cg.gen_closure_defs());
    out.push('\n');
    out.push_str(&main_src);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer;
    use crate::parser;

    fn compile(src: &str) -> Result<String, String> {
        let stmts = lexer::lex(src).and_then(parser::parse_program)?;
        compile_to_c(&stmts, "<test>")
    }

    #[test]
    fn match_block_arm_locals_are_in_scope_for_the_trailing_expression() {
        let c = compile(
            "fn cls(n) { return match n { 1 => { let q = n * 2; q + 1 }, _ => 0 }; }\nprint(cls(1));",
        )
        .unwrap();
        // The declaration and its use must refer to the same generated C name.
        let pos = c.find("v_q_").expect("block-local declaration in C output");
        assert!(
            c[pos + 4..].contains(&c[pos..c[pos..].find(' ').unwrap() + pos]),
            "block-local `q` is not referenced in the arm body"
        );
    }

    #[test]
    fn map_literal_emits_runtime_map() {
        let c = compile("let m = {\"a\": 1, \"b\": [2]}; print(m);").unwrap();
        assert!(c.contains("nv_map_new()"));
        assert!(c.matches("nv_map_set(").count() >= 2);
    }

    #[test]
    fn map_indexing_iteration_and_len_compile() {
        let c = compile(
            "let m = {}; m[\"k\"] = 1; for k in m { print(m[k]); } print(len(m));",
        )
        .unwrap();
        assert!(c.contains("nv_set_index("));
        assert!(c.contains("nv_get_index("));
        assert!(c.contains("nv_iter_len("));
        assert!(c.contains("nv_iter_get("));
    }

    #[test]
    fn map_builtins_resolve() {
        let c = compile("print(has({}, \"a\")); print(keys({})); print(get({}, 1, 2));").unwrap();
        assert!(c.contains("nv_bi_has("));
        assert!(c.contains("nv_bi_keys("));
        assert!(c.contains("nv_bi_get("));
    }

    #[test]
    fn shadowed_map_falls_back_to_vm_desugaring() {
        let c = compile("let map = 5; let m = {\"a\": 1};").unwrap();
        assert!(c.contains("nv_array_from(2,"));
    }

    #[test]
    fn map_literal_too_many_entries_rejected() {
        let pairs: String = (0..32768).map(|i| format!("\"k{}\": {},", i, i)).collect();
        let src = format!("let m = {{{}}};", pairs);
        let e = compile(&src).unwrap_err();
        assert!(e.contains("too many entries in map literal"));
    }

    #[test]
    fn unsupported_constructs_still_rejected() {
        let e = compile("import \"lib.nova\";").unwrap_err();
        assert!(e.contains("import"), "{}", e);
        // Destructuring is supported now: it lowers to the Unpack ops.
        let c = compile("let [a, b] = [1, 2]; print(a);").unwrap();
        assert!(c.contains("nv_unpack_array("), "{}", c);
    }

    #[test]
    fn match_compiles_to_ordered_tests_with_wildcard() {
        let c = compile("let y = match 1 { 1 => 2, _ => 3 }; print(y);").unwrap();
        assert!(c.contains("nv_eqv("), "{}", c);
        assert!(c.contains("Lmatch_arm_"), "{}", c);
        assert!(c.contains("Lmatch_end_"), "{}", c);
        // A wildcard arm means no impossible-match assert.
        assert!(!c.contains("no matching arm in match"), "{}", c);
    }

    #[test]
    fn match_without_wildcard_asserts() {
        let c = compile("let y = match 1 { 1 => 2 }; print(y);").unwrap();
        assert!(c.contains("no matching arm in match"), "{}", c);
    }

    #[test]
    fn closure_emits_closure_table_and_value() {
        let c = compile("let f = fn(x) { x + 1; }; print(f(2));").unwrap();
        assert!(c.contains("NvClosureDef nvc_0"), "{}", c);
        assert!(c.contains("nv_make_closure(&nvc_0, 0, NULL)"), "{}", c);
        assert!(c.contains("NvVal nova_clo_0(int argc, NvVal *argv, NvVal *caps"), "{}", c);
        // The trailing expression of the body is returned.
        assert!(c.contains("return t"), "{}", c);
    }

    #[test]
    fn closure_captures_visible_locals_in_order() {
        let c = compile("fn go() { let a = 1; let b = 2; return fn() { a + b; }; } print(go()());")
            .unwrap();
        assert!(c.contains("nv_make_closure(&nvc_0, 2,"), "{}", c);
        assert!(c.contains("NvVal v_a_"), "{}", c);
        // Captures bound from caps after (empty) params.
        assert!(c.contains("= caps[0];") && c.contains("= caps[1];"), "{}", c);
    }

    #[test]
    fn try_catch_emits_handler_depth_and_catch_binding() {
        let c = compile("try { throw \"boom\"; } catch e { print(e); }").unwrap();
        assert!(c.contains("nv_handler_depth++"), "{}", c);
        assert!(c.contains("nv_handler_depth--"), "{}", c);
        assert!(c.contains("Lcatch_"), "{}", c);
        assert!(c.contains("nv_throw_val("), "{}", c);
        assert!(c.contains("nv_exc_val"), "{}", c);
    }

    #[test]
    fn return_inside_try_pops_handler() {
        let c = compile("fn f() { try { return 1; } catch e { return 2; } } print(f());")
            .unwrap();
        assert!(c.contains("nv_handler_depth -= 1;"), "{}", c);
    }

    #[test]
    fn break_inside_try_pops_handler() {
        let c = compile("while true { try { break; } catch e { } }").unwrap();
        assert!(c.contains("nv_handler_depth -= 1;"), "{}", c);
    }

    #[test]
    fn hof_calls_desugar_to_inline_loops() {
        let c = compile("let xs = map([1, 2], fn(x) { x * 2; }); print(xs);").unwrap();
        assert!(c.contains("nv_iter_len("), "{}", c);
        assert!(c.contains("nv_iter_get("), "{}", c);
        assert!(c.contains("nv_bi_push("), "{}", c);
        // Exactly one closure: the callback.
        assert!(c.contains("NvClosureDef nvc_0") && !c.contains("NvClosureDef nvc_1"), "{}", c);
    }

    #[test]
    fn match_bindings_and_block_arms_emit() {
        let c = compile(
            "let v = match 3 { n if n > 1 => { let d = n * 2; d + 1 }, _ => 0 };",
        )
        .unwrap();
        // The binding is a C local initialized from the scrutinee temp.
        assert!(c.contains("NvVal v_n_"), "{}", c);
        // The block arm's statements are emitted.
        assert!(c.contains("nv_mul("), "{}", c);
    }

    #[test]
    fn match_range_patterns_compare_bounds() {
        let c = compile("let v = match 5 { 1..=5 => \"in\", _ => \"out\" };").unwrap();
        assert!(c.contains("nv_ge("), "{}", c);
        assert!(c.contains("nv_le("), "{}", c);
        let c = compile("let v = match 5 { 1..5 => \"in\", _ => \"out\" };").unwrap();
        assert!(c.contains("nv_lt("), "{}", c);
    }

    #[test]
    fn match_or_patterns_must_bind_consistently() {
        let err = compile("let v = match 1 { 1 | n => n };").unwrap_err();
        assert!(
            err.contains("or-pattern alternatives must bind the same names"),
            "{}",
            err
        );
    }
}
