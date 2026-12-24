/**
 * Tree-sitter grammar for the Nova programming language (v0.6).
 *
 * Derived from the reference implementation:
 *   src/lexer.rs   - tokens, keywords, operators, number/string rules
 *   src/parser.rs  - statement forms and the expression precedence ladder
 *   spec/nova.ebnf - v0.1 grammar plus the v0.5 additions
 *   docs/CHEATSHEET.md
 *
 * Precedence ladder (low -> high), exactly as parse_expr() chains:
 *   ternary  ? :
 *   range    .. ..=
 *   || or
 *   && and
 *   |            (bitwise or; in match patterns `|` separates patterns)
 *   ^
 *   &
 *   == !=
 *   < <= > >=
 *   << >>
 *   + -
 *   * / %
 *   unary  - ! ~ not
 *   **           (right assoc, binds tighter than unary: -2**2 == -(2**2))
 *   postfix f(...) x[i] x.field
 *   primary
 */
module.exports = grammar({
  name: 'nova',

  extras: $ => [
    /\s/,
    $.line_comment,
    $.block_comment,
  ],

  word: $ => $.identifier,

  rules: {
    // ---- program & statements -------------------------------------------
    // parse_program: statements until EOF. A statement that does not end in
    // a block requires `;` (expect_semi also tolerates the missing `;` right
    // before a closing `}` of a block).
    source_file: $ => repeat($._top_level_item),

    _top_level_item: $ => choice(
      seq($._semi_statement, ';'),
      $._block_statement,
    ),

    // prec(1) resolves the block-vs-map reduce/reduce conflict in favour of
    // block: `{ }` at statement start is a block, `{ }(x);` is the block
    // followed by a parenthesized expression statement (not an empty map
    // called with `(x)`). In expression positions no such conflict exists.
    block: $ => prec(1, seq(
      '{',
      repeat(choice(
        seq($._semi_statement, ';'),
        $._block_statement,
      )),
      optional($._semi_statement),
      '}',
    )),

    // Statements terminated by `;` (parse_stmt: import, let, return, break,
    // continue, throw, struct, expression-led).
    _semi_statement: $ => choice(
      $.import_statement,
      $.let_statement,
      $.return_statement,
      $.break_statement,
      $.continue_statement,
      $.throw_statement,
      $.struct_declaration,
      $.expression_statement,
    ),

    // Statements that end in a block and take no `;` (fn, if, while, loop,
    // for, try, standalone block).
    _block_statement: $ => choice(
      $.fn_declaration,
      $.if_statement,
      $.while_statement,
      $.loop_statement,
      $.for_statement,
      $.try_statement,
      // `{` at statement start is always a block, never a map literal.
      $.block,
    ),

    import_statement: $ => seq(
      'import',
      field('path', $.string),
    ),

    let_statement: $ => seq(
      'let',
      field('name', $.identifier),
      '=',
      field('value', $._expr),
    ),

    return_statement: $ => seq(
      'return',
      optional($._expr),
    ),

    break_statement: $ => 'break',
    continue_statement: $ => 'continue',

    throw_statement: $ => seq(
      'throw',
      field('value', $._expr),
    ),

    fn_declaration: $ => seq(
      'fn',
      field('name', $.identifier),
      field('parameters', $.parameter_list),
      field('body', $.block),
    ),

    parameter_list: $ => seq(
      '(',
      optional(seq(
        $.identifier,
        repeat(seq(',', $.identifier)),
        optional(','),
      )),
      ')',
    ),

    if_statement: $ => seq(
      'if',
      field('condition', $._expr),
      field('consequence', $.block),
      repeat(choice(
        seq('elif', field('condition', $._expr), $.block),
        seq('else', 'if', field('condition', $._expr), $.block),
      )),
      optional(seq('else', field('alternative', $.block))),
    ),

    while_statement: $ => seq(
      'while',
      field('condition', $._expr),
      field('body', $.block),
    ),

    loop_statement: $ => seq(
      'loop',
      field('body', $.block),
    ),

    for_statement: $ => seq(
      'for',
      field('first', $.identifier),
      optional(seq(',', field('second', $.identifier))),
      'in',
      field('iterable', $._expr),
      field('body', $.block),
    ),

    try_statement: $ => seq(
      'try',
      field('body', $.block),
      'catch',
      field('exception', $.identifier),
      field('handler', $.block),
    ),

    struct_declaration: $ => seq(
      'struct',
      field('name', $.identifier),
      '{',
      optional(seq(
        $.struct_field,
        repeat(seq(',', $.struct_field)),
        optional(','),
      )),
      '}',
    ),

    struct_field: $ => seq(
      field('name', $.identifier),
      optional(seq('=', field('default', $._expr))),
    ),

    // expression [ assign_op expression ] ;
    expression_statement: $ => seq(
      $._expr,
      optional(seq(field('operator', $._assign_operator), field('value', $._expr))),
    ),

    _assign_operator: $ => choice('=', '+=', '-=', '*=', '/=', '%=', '**='),

    // ---- expressions ------------------------------------------------------
    _expr: $ => choice(
      $.ternary_expression,
      $._range,
    ),

    // cond ? then : else   (right assoc, lowest precedence; condition is a
    // range-level expression, both branches are full expressions)
    ternary_expression: $ => prec.right(1, seq(
      field('condition', $._range),
      '?',
      field('consequence', $._expr),
      ':',
      field('alternative', $._expr),
    )),

    _range: $ => choice($.range_expression, $._or),

    // a..b / a..=b   (non associative: operands are ||-level)
    range_expression: $ => prec(2, seq(
      field('start', $._or),
      field('operator', $.range_operator),
      field('end', $._or),
    )),

    range_operator: $ => choice('..', '..='),

    _or: $ => choice($.logical_or_expression, $._and),
    _or_operator: $ => choice('||', 'or'),

    logical_or_expression: $ => prec.left(3, seq(
      $._and,
      repeat1(seq($._or_operator, $._and)),
    )),

    _and: $ => choice($.logical_and_expression, $._bit_or),
    _and_operator: $ => choice('&&', 'and'),

    logical_and_expression: $ => prec.left(4, seq(
      $._bit_or,
      repeat1(seq($._and_operator, $._bit_or)),
    )),

    _bit_or: $ => choice($.bitwise_or_expression, $._bit_xor),

    bitwise_or_expression: $ => prec.left(5, seq(
      $._bit_xor,
      repeat1(seq('|', $._bit_xor)),
    )),

    _bit_xor: $ => choice($.bitwise_xor_expression, $._bit_and),

    bitwise_xor_expression: $ => prec.left(6, seq(
      $._bit_and,
      repeat1(seq('^', $._bit_and)),
    )),

    _bit_and: $ => choice($.bitwise_and_expression, $._equality),

    bitwise_and_expression: $ => prec.left(7, seq(
      $._equality,
      repeat1(seq('&', $._equality)),
    )),

    _equality: $ => choice($.equality_expression, $._comparison),

    equality_expression: $ => prec.left(8, seq(
      $._comparison,
      repeat1(seq(choice('==', '!='), $._comparison)),
    )),

    _comparison: $ => choice($.comparison_expression, $._shift),

    comparison_expression: $ => prec.left(9, seq(
      $._shift,
      repeat1(seq(choice('<', '<=', '>', '>='), $._shift)),
    )),

    _shift: $ => choice($.shift_expression, $._additive),

    shift_expression: $ => prec.left(10, seq(
      $._additive,
      repeat1(seq(choice('<<', '>>'), $._additive)),
    )),

    _additive: $ => choice($.additive_expression, $._multiplicative),

    additive_expression: $ => prec.left(11, seq(
      $._multiplicative,
      repeat1(seq(choice('+', '-'), $._multiplicative)),
    )),

    _multiplicative: $ => choice($.multiplicative_expression, $._unary),

    multiplicative_expression: $ => prec.left(12, seq(
      $._unary,
      repeat1(seq(choice('*', '/', '%'), $._unary)),
    )),

    _unary: $ => choice($.unary_expression, $._power),

    unary_expression: $ => prec.right(13, seq(
      field('operator', choice('-', '!', '~', 'not')),
      field('operand', $._unary),
    )),

    _power: $ => choice($.power_expression, $._postfix),

    power_expression: $ => prec.right(14, seq(
      field('base', $._postfix),
      '**',
      field('exponent', $._unary),
    )),

    _postfix: $ => choice(
      $.call_expression,
      $.index_expression,
      $.field_expression,
      $._primary,
    ),

    call_expression: $ => prec.left(15, seq(
      field('function', $._postfix),
      field('arguments', $.argument_list),
    )),

    argument_list: $ => seq(
      '(',
      optional(seq(
        $._expr,
        repeat(seq(',', $._expr)),
        optional(','),
      )),
      ')',
    ),

    index_expression: $ => prec.left(15, seq(
      field('object', $._postfix),
      '[',
      field('index', $._expr),
      ']',
    )),

    field_expression: $ => prec.left(15, seq(
      field('object', $._postfix),
      '.',
      field('field', $.identifier),
    )),

    _primary: $ => choice(
      $.integer,
      $.float,
      $.string,
      $.f_string,
      $.boolean,
      $.nil,
      $.identifier,
      $.parenthesized_expression,
      $.array,
      $.map,
      $.lambda_expression,
      $.match_expression,
    ),

    parenthesized_expression: $ => seq('(', $._expr, ')'),

    array: $ => seq(
      '[',
      optional(seq(
        $._expr,
        repeat(seq(',', $._expr)),
        optional(','),
      )),
      ']',
    ),

    // Map literal: only reachable in expression position; `{` at statement
    // start is a block (see _block_statement prec).
    map: $ => seq(
      '{',
      optional(seq(
        $.map_entry,
        repeat(seq(',', $.map_entry)),
        optional(','),
      )),
      '}',
    ),

    map_entry: $ => seq(
      field('key', $._expr),
      ':',
      field('value', $._expr),
    ),

    lambda_expression: $ => seq(
      'fn',
      field('parameters', $.parameter_list),
      field('body', $.block),
    ),

    // match scrutinee { pat | pat if guard => expr, ... }
    match_expression: $ => seq(
      'match',
      field('value', $._expr),
      '{',
      optional(seq(
        $.match_arm,
        repeat(seq(',', $.match_arm)),
        optional(','),
      )),
      '}',
    ),

    match_arm: $ => seq(
      field('pattern', $.match_pattern),
      optional($.match_guard),
      '=>',
      field('body', $._expr),
    ),

    match_guard: $ => seq('if', $._expr),

    match_pattern: $ => choice($.wildcard, $._pattern_sequence),

    _pattern_sequence: $ => seq($._pattern, repeat(seq('|', $._pattern))),

    wildcard: $ => '_',

    // Patterns are parsed with `|` disabled (parser.rs no_pipe flag), so the
    // bitwise-or level is replaced by a plain bitwise-xor operand.
    _pattern: $ => $._pattern_range,

    _pattern_range: $ => choice($.pattern_range_expression, $._pattern_or),

    pattern_range_expression: $ => prec(2, seq(
      $._pattern_or,
      $.range_operator,
      $._pattern_or,
    )),

    _pattern_or: $ => prec.left(3, seq(
      $._pattern_and,
      repeat(seq($._or_operator, $._pattern_and)),
    )),

    _pattern_and: $ => prec.left(4, seq(
      $._bit_xor,
      repeat(seq($._and_operator, $._bit_xor)),
    )),

    // ---- lexical ----------------------------------------------------------
    boolean: $ => choice('true', 'false'),

    nil: $ => 'nil',

    identifier: $ => /[a-zA-Z_][a-zA-Z0-9_]*/,

    integer: $ => token(/\d+/),

    // 1.5, 1e3, 2.5E-2, 1e+6 - exponent only valid with at least one digit.
    float: $ => token(choice(
      /\d+\.\d+/,
      /\d+(\.\d+)?[eE][+-]?\d+/,
    )),

    escape_sequence: $ => token.immediate(seq(
      '\\',
      choice('n', 't', 'r', '\\', '"', '0', "'", '{', '}'),
    )),

    // The opening quote and the leading content are one token: a comment
    // extra can otherwise out-match the content when a string starts with
    // `//` or `/*` (e.g. "// not a comment"). After an escape/interpolation
    // the boundary still exists, so `"\n// x"` remains a known edge case.
    string: $ => seq(
      $._string_open,
      repeat(choice($.escape_sequence, $._string_content)),
      token.immediate('"'),
    ),

    _string_open: $ => token(seq('"', /[^"\\\n]*/)),

    _string_content: $ => token.immediate(/[^"\\\n]+/),

    // f-strings: the `f` prefix enables `{expr}` interpolation. The
    // interpolation content is parsed as a real expression, so nested
    // strings and nested f-strings work: f"{f"{n}"}". Escapes (\{ \}) are
    // still distinct nodes and `{` in the body always opens interpolation.
    // Every token after `f"` is immediate so comment extras can never
    // compete with string content (e.g. f"// x").
    f_string: $ => seq(
      $._fstring_open,
      repeat(choice($.escape_sequence, $.interpolation, $._fstring_content)),
      token.immediate('"'),
    ),

    _fstring_open: $ => token(seq('f"', /[^"\\\n{]*/)),

    _fstring_content: $ => token.immediate(/[^"\\\n{]+/),

    interpolation: $ => seq(token.immediate('{'), $._expr, '}'),

    line_comment: $ => token(seq('//', /[^\n]*/)),

    // Non-nested: the first `*/` closes the comment.
    block_comment: $ => token(seq('/*', /[^*]*\*+([^/*][^*]*\*+)*/, '/')),
  },
});
