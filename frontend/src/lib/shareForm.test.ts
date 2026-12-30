import { describe, expect, it } from "vitest";
import { parseShareParams } from "./shareForm";

const parse = (query: string) => parseShareParams(new URLSearchParams(query));

describe("parseShareParams", () => {
  it("title・text・url を1つの本文にまとめる", () => {
    expect(parse("text=こんにちは").content).toEqual({ text: "こんにちは" });
    expect(parse("title=題名&text=本文&url=https://example.com/a").content.text).toBe(
      "[ 題名 ]\n本文\nhttps://example.com/a",
    );
    expect(parse("text=1行目%0A2行目%20%23tag").content.text).toBe("1行目\n2行目 #tag");
    expect(parse("").content).toEqual({ text: "" });
  });

  it("text の先頭が title と同じなら重ねない", () => {
    expect(parse("title=題名&text=題名 続き&url=https://example.com/").content.text).toBe(
      "[ 題名 ]\n続き\nhttps://example.com/",
    );
  });

  it("url はエンコードした形にし、URL でなければそのまま入れる", () => {
    expect(parse("url=https://example.com/日本").content.text).toBe(
      "https://example.com/%E6%97%A5%E6%9C%AC",
    );
    expect(parse("url=foo").content.text).toBe("foo");
  });

  it("公開範囲と localOnly を配送先に反映する", () => {
    expect(parse("visibility=public").content).toEqual({ text: "", visibility: "public" });
    expect(parse("visibility=home").content).toEqual({ text: "", visibility: "unlisted" });
    for (const v of ["followers", "specified"]) {
      expect(parse(`visibility=${v}`).content).toEqual({
        text: "",
        visibility: "followers_only",
        deliverBsky: false,
      });
    }
    expect(parse("visibility=unknown&localOnly=0").content).toEqual({ text: "" });
    expect(parse("localOnly=1").content).toEqual({
      text: "",
      deliverFedi: false,
      deliverBsky: false,
    });
  });

  it("返信先・引用元は ID を URL より優先する", () => {
    expect(parse("replyId=1&replyUri=https://example.com/n").reply).toEqual({ id: "1" });
    expect(parse("renoteUri=https://example.com/n").quote).toEqual({ uri: "https://example.com/n" });
    expect(parse("text=a")).toMatchObject({ reply: null, quote: null });
  });
});
