# Automatic downloads with RSS

Nebula can check your indexers' new releases and grab the ones you describe with rules. It's in **Indexers → RSS** on a computer and **Settings → RSS** on a phone.

## Feeds

Every indexer has a feed with its new releases, and you can add RSS addresses of your own. Each one is checked every 15 minutes, or whatever you set (5 at least), and only if an active rule uses it. The checks count in the indexer's statistics, because they also count in your account's limit.

- Nebula also checks while the queue is paused. What it grabs waits in the queue.
- If more has been published than fits in one page since the last check, Nebula asks for the next ones, up to 10.
- **Check now** checks every feed at once.

## Rules

| Option | What it does |
|---|---|
| Feeds it applies to | All of them, or the ones you choose. If you remove the only feed of a rule, the rule stops grabbing; it doesn't switch to all the feeds. |
| Words that must appear | All of them, as whole words, ignoring case and dots. Quotes for phrases: `"web dl"`. |
| Regular expression | Instead of words, for the full title and ignoring case. Lookahead such as `(?!…)` works. |
| Excluded words | None of them can appear. |
| Size, categories | A range in MB and the Newznab categories. |
| Only new releases | On by default: nothing published before you created the rule. |
| Category, method, folder | Where it goes, as in the add window. Left alone, the item's Newznab category decides ([categories](CATEGORIES.md)). |

**Preview** shows the items in the current feeds, which ones would match and why the others wouldn't.

A release that is already in the queue or completed in History isn't grabbed again. One that failed can be, if it's posted again.

## When an NZB can't be downloaded

Indexers limit how many NZBs you can grab per day, and sometimes they fail. Nebula then asks your other indexers for the same release. If none has it, it tries again after 5, 15 and 30 minutes, then 1, 2, 4, 8 and 12 hours: a bit more than a day, which is what a daily limit takes to reset. **Automatic grabs** lists every grab, with the reason when one fails.

On Android, RSS only works while Nebula is open. For something that's always watching, use the desktop app or [nebula-server](SERVER.md).
