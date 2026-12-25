import { Fragment } from "react";

/**
 * A server's message with its `` `code` `` spans drawn as code.
 *
 * The operator writes its conditions the way it writes its CLI output:
 * identifiers in backticks (``namespace `billing` has not opted in``). Shown
 * raw, the backticks are noise and the identifier does not look like
 * something to copy. The text is split on backtick pairs and every piece is
 * rendered as a React text node — nothing is parsed as markup, so a message
 * can never inject any. An unpaired backtick stays as written.
 */
export function Message({ text }: { text: string }) {
  const parts = text.split("`");
  // An even number of pieces means an odd number of backticks: the last one
  // opens a span nobody closed, so it and what follows stay literal.
  const paired = parts.length % 2 === 1 ? parts.length : parts.length - 1;
  return (
    <>
      {parts.map((part, index) => {
        // The pieces of one message never reorder, so the index is a stable key.
        const key = String(index);
        if (index >= paired) return <Fragment key={key}>{`\`${part}`}</Fragment>;
        if (index % 2 === 0 || part.length === 0) {
          // Between two backticks with nothing inside: keep the pair as typed.
          return <Fragment key={key}>{index % 2 === 0 ? part : "``"}</Fragment>;
        }
        return (
          <code key={key} className="message__code">
            {part}
          </code>
        );
      })}
    </>
  );
}
