// Structured data for the served page. The FAQ in src/index.html is the only
// copy of its questions and answers: this writes them into the page as a
// schema.org FAQPage. Used by build.mjs and the dev server.

const MARK = "<!-- faq-schema -->";
const ENTITIES = { amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: " " };

/** The text of an HTML fragment, as a reader sees it. */
function text(html) {
  return html
    .replace(/<!--[\s\S]*?-->/g, "")
    .replace(/<\/(p|li)>/g, " ")
    .replace(/<[^>]+>/g, "")
    .replace(/&(#x?[\da-f]+|\w+);/gi, (all, name) => {
      if (name[0] !== "#") {
        if (!(name in ENTITIES)) throw new Error(`FAQ: unknown entity ${all}`);
        return ENTITIES[name];
      }
      return String.fromCodePoint(/^#x/i.test(name) ? parseInt(name.slice(2), 16) : Number(name.slice(1)));
    })
    .replace(/\s+/g, " ")
    .trim();
}

/** The questions and answers in `html`: each <h3> of the #faq section,
 *  and what follows it. Throws if there are none or one is empty. */
export function faqEntries(html) {
  const section = /<section\b[^>]*\bid="faq"[^>]*>([\s\S]*?)<\/section>/.exec(html)?.[1] ?? "";
  const entries = [...section.matchAll(/<h3\b[^>]*>([\s\S]*?)<\/h3>([\s\S]*?)(?=<h3\b|$)/g)]
    .map(([, question, answer]) => ({ question: text(question), answer: text(answer) }));
  if (!entries.length) throw new Error("FAQ: no questions found in #faq");
  for (const { question, answer } of entries) {
    if (!question) throw new Error("FAQ: an entry has no question");
    if (!answer) throw new Error(`FAQ: no answer to "${question}"`);
  }
  return entries;
}

/** `html` with its FAQPage in place of the marker comment. */
export function withSchema(html) {
  if (html.split(MARK).length !== 2) throw new Error(`FAQ: the page needs one ${MARK}`);
  const page = {
    "@context": "https://schema.org",
    "@type": "FAQPage",
    mainEntity: faqEntries(html).map(({ question, answer }) => ({
      "@type": "Question",
      name: question,
      acceptedAnswer: { "@type": "Answer", text: answer },
    })),
  };
  const json = JSON.stringify(page, null, 1).replaceAll("<", "\\u003c");
  return html.replace(MARK, () => `<script type="application/ld+json">\n${json}\n</script>`);
}
