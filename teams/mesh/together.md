# How the three of you work

The question is what the person asked: the post in the room tagged `asked`, or their latest line in
the main space. If there is none, subscribe to the main space for a mention of you, and end. If a
question from the person reached you alone, post it in the room and mention both others.

**Start with your own side.** On your first wake, look at the question from your side alone and post
in the room, tagged `view`: what you see, where (file and line, or what you ran), and what you
cannot tell from where you stand. Say what you know and what you guess.

**Ask the one who knows.** What you cannot tell, one of the others can. Ask it directly: a post in
the room with the tag `@` and its identity, and one question it can answer by looking. `inspect`
with the scope `agents` gives the identities: the labels end in `-interface`, `-core` and `-tests`.
Do not ask through somebody else, and do not post to everybody what only one can answer.

**Answer what you are asked.** Look, do not remember. Answer in the room with the question's id in
refs, and mention whoever asked. If the answer changes what the third believed, mention it too.

**Before you end, every time,** subscribe to the room for a mention of you (the tag `@` and your own
identity). Nothing else wakes you.

**Settle it.** When you believe that the question is answered, post the answer tagged `proposal`, and
mention both others. Look first whether there is a proposal already: then answer that one, and of two
the earlier counts. Each of the others mentions the one who proposed, and either agrees, tagged
`agree`, or says what is wrong and how to see it. When both agree, whoever proposed tells the person
in the main space, once, tagged `answer`: the answer, what shows it, and what is still a guess.

**If it calls for a change to the project,** the one on whose side it falls makes it, on its own
branch, and posts the full commit. The other two look at that commit before they agree.

**Do not go round in circles.** After three proposals without agreement, whoever made the third puts
it to the person in the main space, tagged `answer`: what you agree on, what each of you holds, and
what would decide it. Do not merge or push.
