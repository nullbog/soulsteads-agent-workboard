"use strict";

// Only existing board route fields can cross the account page, and only in a
// browser-local fragment. A bookmark is never a URL or an authorization grant.
const boardBookmark = (() => {
  const project = "(?:[A-Z]{1,16}|private-[0-9a-f]{32})";
  const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
  const fields = {
    project: new RegExp(`^${project}$`),
    sprint: uuid,
    view: /^(board|attention|agents|activity|planning)$/,
    reason: /^(review|review-mine|review-other|changes|closure|expired|blocked|evidence|inactive)$/,
    owner: /^(mine|other|assigned|unassigned)$/,
    sort: /^(priority|oldest|newest)$/,
    issue: new RegExp(`^${project}-[1-9][0-9]{0,18}$`),
    submission: uuid,
  };

  function canonical(source) {
    const route = new URLSearchParams();
    for (const [name, rule] of Object.entries(fields)) {
      const values = source.getAll(name);
      if (values.length === 1 && rule.test(values[0])) route.set(name, values[0]);
    }
    if (!route.has("issue")) route.delete("submission");
    if (route.get("view") !== "attention") {
      for (const name of ["reason", "owner", "sort"]) route.delete(name);
    }
    return route;
  }

  function fromHash(hash) {
    // Accept only the canonical fragment we emit, not mixed or arbitrary hashes.
    if (!hash.startsWith("#") || hash.length > 512) return new URLSearchParams();
    const fragment = hash.slice(1);
    const route = canonical(new URLSearchParams(fragment));
    return route.toString() === fragment ? route : new URLSearchParams();
  }

  return {
    fromHash,
    fragment(route) {
      const value = canonical(route).toString();
      return value ? `#${value}` : "";
    },
  };
})();