//! Tests for `column.in_query(query.filter(id.eq(x).and(other)).select(id))`:
//! a condition next to an equality on the selected key must decide the result
//! too, plain and negated.

use crate::prelude::*;

use toasty::stmt::{Expr, List, Query};

#[derive(Debug, toasty::Model)]
struct Author {
    #[key]
    #[auto]
    id: uuid::Uuid,

    name: String,

    nick: Option<String>,

    rank: i64,
}

#[derive(Debug, toasty::Model)]
struct Post {
    #[key]
    #[auto]
    id: uuid::Uuid,

    title: String,

    #[index]
    author_id: uuid::Uuid,

    #[belongs_to(key = author_id, references = id)]
    author: toasty::Deferred<Author>,
}

/// One value per author and attribute.
#[derive(Debug, toasty::Model)]
#[key(author_id, attribute_id)]
struct AuthorValue {
    author_id: uuid::Uuid,

    attribute_id: i64,

    text: Option<String>,

    #[belongs_to(key = author_id, references = id)]
    author: toasty::Deferred<Author>,
}

/// `ann` and `mia`, each with one post named after them and one value holding
/// their name.
async fn setup(t: &mut Test) -> Result<(toasty::Db, Author)> {
    let mut db = t.setup_db(models!(Author, Post, AuthorValue)).await;

    let mut authors = vec![];
    for (name, rank) in [("ann", 1), ("mia", 2)] {
        let author = toasty::create!(Author {
            name: name,
            rank: rank
        })
        .exec(&mut db)
        .await?;
        toasty::create!(Post {
            title: name,
            author_id: author.id
        })
        .exec(&mut db)
        .await?;
        toasty::create!(AuthorValue {
            author_id: author.id,
            attribute_id: 7,
            text: name.to_string()
        })
        .exec(&mut db)
        .await?;
        authors.push(author);
    }

    Ok((db, authors.swap_remove(0)))
}

async fn titles(db: &mut toasty::Db, filter: Expr<bool>) -> Result<Vec<String>> {
    let posts: Vec<Post> = Post::filter(filter).exec(db).await?;
    let mut titles: Vec<_> = posts.into_iter().map(|post| post.title).collect();
    titles.sort_unstable();
    Ok(titles)
}

#[driver_test(requires(sql))]
pub async fn foreign_key_in_query_keeps_every_condition(t: &mut Test) -> Result<()> {
    let (mut db, ann) = setup(t).await?;

    let name = || Author::fields().name();
    let nick = || Author::fields().nick();
    let rank = || Author::fields().rank();

    // Per shape, a condition false for `ann` and one true for her.
    for (shape, no, yes) in [
        ("like", name().like("z%"), name().like("a%")),
        ("like.not", name().like("a%").not(), name().like("z%").not()),
        (
            "starts_with",
            name().starts_with("z"),
            name().starts_with("a"),
        ),
        ("eq", name().eq("zed"), name().eq("ann")),
        ("ne", name().ne("ann"), name().ne("zed")),
        ("gt", rank().gt(1), rank().gt(0)),
        ("between", rank().between(5, 9), rank().between(0, 3)),
        (
            "in_list",
            name().in_list(["zed", "bob"]),
            name().in_list(["ann", "bob"]),
        ),
        (
            "in_list.not",
            name().in_list(["ann"]).not(),
            name().in_list(["zed"]).not(),
        ),
        ("null check", nick().is_some(), nick().is_none()),
        (
            "or",
            rank().eq(8).or(rank().eq(9)),
            rank().eq(1).or(rank().eq(9)),
        ),
    ] {
        for (condition, plain, negated) in [
            (no, &[][..], &["ann", "mia"][..]),
            (yes, &["ann"], &["mia"]),
        ] {
            let filter = Post::fields().author_id().in_query(
                Query::<List<Author>>::all()
                    .filter(Author::fields().id().eq(ann.id).and(condition))
                    .select(Author::fields().id()),
            );
            assert_eq!(titles(&mut db, filter.clone()).await?, plain, "{shape}");
            assert_eq!(titles(&mut db, filter.not()).await?, negated, "{shape}.not");
        }
    }

    Ok(())
}

/// The equality is on one part of a composite key, the select takes the other.
#[driver_test(requires(sql))]
pub async fn in_query_on_part_of_a_composite_key_keeps_every_condition(t: &mut Test) -> Result<()> {
    let (mut db, _) = setup(t).await?;

    let text = || AuthorValue::fields().text();

    for (shape, condition, plain, negated) in [
        (
            "like, no row",
            text().like("z%"),
            &[][..],
            &["ann", "mia"][..],
        ),
        ("like", text().like("a%"), &["ann"], &["mia"]),
        ("eq", text().eq("ann"), &["ann"], &["mia"]),
        ("ne", text().ne("ann"), &["mia"], &["ann"]),
        ("is_none", text().is_none(), &[], &["ann", "mia"]),
        ("is_some", text().is_some(), &["ann", "mia"], &[]),
        (
            "in_list",
            text().in_list([Some("mia".to_string())]),
            &["mia"],
            &["ann"],
        ),
    ] {
        let values = || {
            Query::<List<AuthorValue>>::all()
                .filter(
                    AuthorValue::fields()
                        .attribute_id()
                        .eq(7)
                        .and(condition.clone()),
                )
                .select(AuthorValue::fields().author_id())
        };

        // Against the referenced key and against another foreign key.
        for (filter, expected) in [
            (Author::fields().id().in_query(values()), plain),
            (Author::fields().id().in_query(values()).not(), negated),
        ] {
            let authors: Vec<Author> = Author::filter(filter).exec(&mut db).await?;
            let mut names: Vec<_> = authors.iter().map(|author| author.name.as_str()).collect();
            names.sort_unstable();
            assert_eq!(names, expected, "{shape}");
        }

        let filter = Post::fields().author_id().in_query(values());
        assert_eq!(titles(&mut db, filter.clone()).await?, plain, "{shape}");
        assert_eq!(titles(&mut db, filter.not()).await?, negated, "{shape}.not");
    }

    Ok(())
}
