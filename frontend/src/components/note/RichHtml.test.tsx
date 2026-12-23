import { renderToStaticMarkup } from "react-dom/server";
import { MemoryRouter } from "react-router-dom";
import { describe, expect, it } from "vitest";
import RichHtml from "./RichHtml";

function render(html: string) {
  return renderToStaticMarkup(
    <MemoryRouter initialEntries={["/"]}>
      <RichHtml html={html} trailing={<i>末尾</i>} />
    </MemoryRouter>,
  );
}

describe("RichHtml の trailing", () => {
  it("最後の段落の中に入れる", () => {
    expect(render("<p>一</p><p>二</p>\n")).toBe("<p>一</p><p>二<i>末尾</i></p>");
  });

  it("段落で終わらない本文では最後に置く", () => {
    expect(render("一<br>二")).toBe("一<br/>二<i>末尾</i>");
    expect(render("<p>一</p><blockquote>二</blockquote>")).toMatch(/<\/blockquote><i>末尾<\/i>$/);
  });
});
