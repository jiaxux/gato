import { describe, expect, it } from "vitest";
import {
  inlineNodesToPlainText,
  parseInlines,
  parseMarkdown,
  tableToCsv,
  tableToMarkdown,
  type BlockNode,
  type InlineNode,
  type ListNode,
  type MathBlockNode,
  type ParagraphNode,
  type TableNode,
} from "../markdownParser";

function extractMathInlines(nodes: InlineNode[]): string[] {
  const out: string[] = [];
  for (const node of nodes) {
    if (node.type === "mathInline") {
      out.push(node.tex);
    } else if (
      node.type === "strong" ||
      node.type === "em" ||
      node.type === "del"
    ) {
      out.push(...extractMathInlines(node.children));
    } else if (node.type === "link") {
      out.push(...extractMathInlines(node.label));
    }
  }
  return out;
}

describe("markdownParser — LaTeX Math Parsing", () => {
  describe("inline math ($...$ and \\(...\\))", () => {
    it("parses standard single-dollar inline math expressions accurately", () => {
      const cases: Array<[string, string]> = [
        ["$x$", "x"],
        ["$x_i$", "x_i"],
        ["$E = mc^2$", "E = mc^2"],
        ["$\\alpha + \\beta$", "\\alpha + \\beta"],
        ["$O(n \\log n)$", "O(n \\log n)"],
        ["$\\mathbb{R}^3$", "\\mathbb{R}^3"],
        ["$\\mathcal{L}(\\theta)$", "\\mathcal{L}(\\theta)"],
        ["$f(x) = \\frac{1}{2}$", "f(x) = \\frac{1}{2}"],
        ["$2 \\times 2$", "2 \\times 2"],
      ];

      for (const [input, expectedTex] of cases) {
        const nodes = parseInlines(input);
        expect(nodes).toEqual([{ type: "mathInline", tex: expectedTex }]);
      }
    });

    it("parses \\(...\\) inline math delimiters and ignores surrounding spaces", () => {
      const nodes = parseInlines(
        "Compute \\( \\frac{a + b}{2} \\) and \\(\\nabla \\cdot \\mathbf{E} = \\rho / \\varepsilon_0\\).",
      );
      expect(extractMathInlines(nodes)).toEqual([
        "\\frac{a + b}{2}",
        "\\nabla \\cdot \\mathbf{E} = \\rho / \\varepsilon_0",
      ]);
      expect(nodes[0]).toEqual({ type: "text", value: "Compute " });
      expect(nodes[nodes.length - 1]).toEqual({ type: "text", value: "." });
    });

    it("supports multiple inline equations, subscripts/asterisks, ordinals, and emphasis", () => {
      const nodes = parseInlines(
        "For the $n$th step, **$x_i * y_j$** satisfies ($a$,$b$) and [loss $\\mathcal{L}(\\theta)$](https://example.com).",
      );
      expect(extractMathInlines(nodes)).toEqual([
        "n",
        "x_i * y_j",
        "a",
        "b",
        "\\mathcal{L}(\\theta)",
      ]);
      // Must not turn underscores/asterisks inside math into accidental <em>
      expect(nodes.some((n) => n.type === "em")).toBe(false);
      // Bold wrapper around math works cleanly
      const strongNode = nodes.find((n) => n.type === "strong");
      expect(strongNode).toEqual({
        type: "strong",
        children: [{ type: "mathInline", tex: "x_i * y_j" }],
      });
    });

    it("handles escaped dollar signs inside math and literal escaped \\$ outside math", () => {
      const inside = parseInlines("$\\$5 + \\$10 = \\$15$");
      expect(inside).toEqual([{ type: "mathInline", tex: "\\$5 + \\$10 = \\$15" }]);

      const outside = parseInlines("It costs \\$5 and \\$10 today.");
      expect(extractMathInlines(outside)).toEqual([]);
      expect(inlineNodesToPlainText(outside)).toBe("It costs $5 and $10 today.");
    });

    it("never crosses newlines inside single-dollar $...$", () => {
      const nodes = parseInlines("Line one $a +\nline two b$ end");
      expect(extractMathInlines(nodes)).toEqual([]);
    });

    it("does not parse markdown links inside math like $[0, 1](x)$", () => {
      const nodes = parseInlines("Evaluate $[0, 1](x)$ here.");
      expect(extractMathInlines(nodes)).toEqual(["[0, 1](x)"]);
      expect(nodes.some((n) => n.type === "link")).toBe(false);
    });
  });

  describe("currency & shell-variable guards", () => {
    it("rejects currency prices, ranges, and malformed $ delimiters", () => {
      const nonMathInputs = [
        "$5",
        "$19.99",
        "$100k",
        "$10M",
        "$20/mo",
        "Costs $5 to $10 per user.",
        "Between $10 to $20 or $19.99 and $29.99.",
        "Range $5-$10 and $5$10 and $100k/$200k.",
        "Raised $10M ($20M post-money) at $20/mo.",
        "Whitespace guards: $ 5$ and $5 $ and $ x $.",
        "Alnum prefix: foo$bar$ and 100$x$.",
        "Explicit price spans: $100k$ and $10M$ and $20/mo$ and $1,000$.",
      ];

      for (const input of nonMathInputs) {
        const nodes = parseInlines(input);
        expect(extractMathInlines(nodes), `unexpected math in: ${input}`).toEqual(
          [],
        );
      }
    });

    it("rejects shell environment variables, positional params, and brace expansions", () => {
      const shellInputs = [
        "Echo $HOME and $PATH.",
        "Use $HOME/$PATH or $PATH:$HOME/bin.",
        "Args $1 and $2 or $1/$2.",
        "Expand ${VAR} and ${OTHER} or ${VAR}/${OTHER}.",
        'Run echo "$HOME" && echo "$PATH".',
        "Compare ($HOME) and ($PATH).",
        "User $USER@$HOST with PID $$ and $$ in bash.",
        'echo "$$" and "$$"',
      ];

      for (const input of shellInputs) {
        const nodes = parseInlines(input);
        expect(extractMathInlines(nodes), `unexpected math in: ${input}`).toEqual(
          [],
        );
      }
    });

    it("preserves real inline math on the SAME line as currency & shell variables", () => {
      const mixed1 = parseInlines(
        "The fee is $5 (or $19.99/mo) and the loss is $\\mathcal{L}(\\theta) = x^2$.",
      );
      expect(extractMathInlines(mixed1)).toEqual(["\\mathcal{L}(\\theta) = x^2"]);
      expect(inlineNodesToPlainText(mixed1)).toContain("$5");
      expect(inlineNodesToPlainText(mixed1)).toContain("$19.99/mo");

      const mixed2 = parseInlines(
        "Set $PATH and ${VAR}, then evaluate $E = mc^2$ and $O(n \\log n)$.",
      );
      expect(extractMathInlines(mixed2)).toEqual(["E = mc^2", "O(n \\log n)"]);
      expect(inlineNodesToPlainText(mixed2)).toContain("$PATH");
      expect(inlineNodesToPlainText(mixed2)).toContain("${VAR}");

      const mixed3 = parseInlines("Price is $5 ($x$).");
      expect(extractMathInlines(mixed3)).toEqual(["x"]);
    });
  });

  describe("display math blocks ($$...$$, \\[...\\], LaTeX environments)", () => {
    it("parses single-line and multi-line $$...$$ blocks", () => {
      const md = [
        "Before:",
        "$$E = mc^2$$",
        "Middle:",
        "$$",
        "\\int_0^\\infty e^{-x^2}\\,dx = \\frac{\\sqrt{\\pi}}{2}",
        "$$",
        "After.",
      ].join("\n");

      const blocks = parseMarkdown(md);
      expect(blocks.map((b) => b.type)).toEqual([
        "paragraph",
        "mathBlock",
        "paragraph",
        "mathBlock",
        "paragraph",
      ]);
      expect((blocks[1] as MathBlockNode).tex).toBe("E = mc^2");
      expect((blocks[1] as MathBlockNode).closed).toBe(true);
      expect((blocks[3] as MathBlockNode).tex).toBe(
        "\\int_0^\\infty e^{-x^2}\\,dx = \\frac{\\sqrt{\\pi}}{2}",
      );
      expect((blocks[3] as MathBlockNode).closed).toBe(true);
    });

    it("parses single-line and multi-line \\[...\\] display blocks", () => {
      const md = [
        "\\[ a^2 + b^2 = c^2 \\]",
        "",
        "\\[",
        "\\sum_{k=1}^{n} k = \\frac{n(n+1)}{2}",
        "\\]",
      ].join("\n");

      const blocks = parseMarkdown(md);
      expect(blocks).toEqual([
        { type: "mathBlock", tex: "a^2 + b^2 = c^2", closed: true },
        {
          type: "mathBlock",
          tex: "\\sum_{k=1}^{n} k = \\frac{n(n+1)}{2}",
          closed: true,
        },
      ]);
    });

    it("parses standalone LaTeX math environments at block level", () => {
      const envs = [
        "\\begin{equation}\nE = mc^2\n\\end{equation}",
        "\\begin{equation*}F = ma\\end{equation*}",
        "\\begin{align}\na &= b + c \\\\\nd &= e + f\n\\end{align}",
        "\\begin{align*}\nx &= 1\n\\end{align*}",
        "\\begin{gather}\nx = 1 \\\\\ny = 2\n\\end{gather}",
        "\\begin{gather*}\nz = 3\n\\end{gather*}",
        "\\begin{multline}\na + b \\\\\n+ c\n\\end{multline}",
        "\\begin{multline*}\na + b \\\\\n+ c\n\\end{multline*}",
        "\\begin{eqnarray}\na &=& b\n\\end{eqnarray}",
        "\\begin{cases}\nx & x > 0 \\\\\n0 & x \\le 0\n\\end{cases}",
        "\\begin{bmatrix}\n1 & 2 \\\\\n3 & 4\n\\end{bmatrix}",
        "\\begin{pmatrix} a & b \\\\ c & d \\end{pmatrix}",
        "\\begin{vmatrix}\na & b \\\\\nc & d\n\\end{vmatrix}",
      ];

      for (const env of envs) {
        const blocks = parseMarkdown(env);
        expect(blocks, `failed env:\n${env}`).toHaveLength(1);
        expect(blocks[0]).toEqual({
          type: "mathBlock",
          tex: env,
          closed: true,
        });
      }
    });

    it("closes unclosed streaming display math blocks gracefully at EOF", () => {
      const streamingDouble = parseMarkdown("Intro\n$$\n\\frac{1}{");
      expect(streamingDouble).toHaveLength(2);
      expect(streamingDouble[1]).toEqual({
        type: "mathBlock",
        tex: "\\frac{1}{",
        closed: false,
      });

      const streamingEnv = parseMarkdown("\\begin{align}\na &= b +");
      expect(streamingEnv).toEqual([
        { type: "mathBlock", tex: "\\begin{align}\na &= b +", closed: false },
      ]);
    });

    it("supports display & inline math inside blockquotes, callouts, headings, lists, and tables", () => {
      const md = [
        "## Theorem: $E = mc^2$",
        "",
        "> [!NOTE]",
        "> Identity:",
        "> $$",
        "> e^{i\\pi} + 1 = 0",
        "> $$",
        "",
        "- Norm $\\|x\\|_2$ in $\\mathbb{R}^d$",
        "- Inline display: $$a^2 + b^2 = c^2$$",
        "",
        "| Metric | Expression | Price |",
        "| --- | --- | ---: |",
        "| Abs | $|x|$ | $10 |",
        "| Norm | $\\|x\\|_2$ | $20 |",
      ].join("\n");

      const blocks = parseMarkdown(md);
      expect(blocks[0].type).toBe("heading");
      if (blocks[0].type === "heading") {
        expect(extractMathInlines(blocks[0].children)).toEqual(["E = mc^2"]);
      }

      expect(blocks[1].type).toBe("blockquote");
      if (blocks[1].type === "blockquote") {
        expect(blocks[1].callout).toBe("note");
        const mathChild = blocks[1].children.find(
          (c): c is MathBlockNode => c.type === "mathBlock",
        );
        expect(mathChild?.tex).toBe("e^{i\\pi} + 1 = 0");
      }

      const list = blocks[2] as ListNode;
      expect(list.type).toBe("list");
      expect(extractMathInlines(list.items[0].inlines)).toEqual([
        "\\|x\\|_2",
        "\\mathbb{R}^d",
      ]);
      expect(extractMathInlines(list.items[1].inlines)).toEqual([
        "a^2 + b^2 = c^2",
      ]);

      const table = blocks[3] as TableNode;
      expect(table.type).toBe("table");
      expect(table.rows).toHaveLength(2);
      // Pipes inside `$|x|$` and `$\|x\|_2$` do NOT split table cells, and `\|` stays intact!
      expect(extractMathInlines(table.rows[0][1])).toEqual(["|x|"]);
      expect(extractMathInlines(table.rows[1][1])).toEqual(["\\|x\\|_2"]);
      // Currency column stays plain text
      expect(extractMathInlines(table.rows[0][2])).toEqual([]);
      expect(inlineNodesToPlainText(table.rows[0][2])).toBe("$10");
      expect(tableToCsv(table)).toContain("|x|");
      expect(tableToMarkdown(table)).toContain("$\\|x\\|_2$");
    });
  });

  describe("code immunity, media path preservation & O(N) safety", () => {
    it("never parses math inside fenced code blocks or inline code spans", () => {
      const md = [
        "Inline code `$E = mc^2$` and `\\(x + y\\)` stay literal.",
        "",
        "```bash",
        "$$",
        "E = mc^2",
        "$$",
        "echo $HOME $PATH",
        "\\begin{align} a &= b \\end{align}",
        "```",
      ].join("\n");

      const blocks = parseMarkdown(md);
      expect(blocks).toHaveLength(2);
      const para = blocks[0] as ParagraphNode;
      expect(extractMathInlines(para.children)).toEqual([]);
      expect(
        para.children.filter((n) => n.type === "code").map((n) => n.value),
      ).toEqual(["$E = mc^2$", "\\(x + y\\)"]);

      expect(blocks[1].type).toBe("code");
      if (blocks[1].type === "code") {
        expect(blocks[1].lang).toBe("bash");
        expect(blocks[1].value).toContain("E = mc^2");
      }
    });

    it("preserves 100% of existing media path extraction alongside math", () => {
      const md = [
        "Loss $\\mathcal{L}(\\theta)$ plotted in `~/Code/gato/desktop/assets/rico-icon.png` and paper.pdf#page=4.",
        "",
        "$$\\hat{y} = \\arg\\max_k p(y=k \\mid x)$$",
        "",
        "- `figures/loss.png` with learning rate $\\eta = 10^{-3}$",
      ].join("\n");

      const blocks = parseMarkdown(md);
      expect(blocks.map((b: BlockNode) => b.type)).toEqual([
        "paragraph",
        "mathBlock",
        "list",
      ]);

      const para = blocks[0] as ParagraphNode;
      expect(extractMathInlines(para.children)).toEqual(["\\mathcal{L}(\\theta)"]);
      expect(para.attachments).toEqual([
        {
          src: "~/Code/gato/desktop/assets/rico-icon.png",
          alt: "rico-icon.png",
          kind: "image",
          inferred: true,
        },
        {
          src: "paper.pdf#page=4",
          alt: "paper.pdf",
          kind: "pdf",
          inferred: true,
        },
      ]);

      const list = blocks[2] as ListNode;
      expect(list.items[0].attachments).toEqual([
        {
          src: "figures/loss.png",
          alt: "loss.png",
          kind: "image",
          inferred: true,
        },
      ]);
      expect(extractMathInlines(list.items[0].inlines)).toEqual(["\\eta = 10^{-3}"]);
    });

    it("parses adversarial 100 KB math inputs in strictly linear O(N) time", () => {
      const adversarialInputs = [
        "$".repeat(100_000),
        "$a ".repeat(33_000),
        "$$".repeat(50_000),
        "$$foo\n".repeat(16_000),
        "\\[bar\n".repeat(16_000),
        "\\(".repeat(50_000),
        "\\begin{align}\n".repeat(7_000),
        "$5 to $10 ".repeat(10_000),
        "$HOME/$PATH ".repeat(8_000),
      ];

      for (const input of adversarialInputs) {
        const start = performance.now();
        const blocks = parseMarkdown(input, { chatTokens: true });
        const elapsedMs = performance.now() - start;

        expect(blocks.length).toBeGreaterThan(0);
        expect(elapsedMs).toBeLessThan(200);
      }
    });
  });
});
