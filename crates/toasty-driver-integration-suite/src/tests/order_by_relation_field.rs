//! Ordering by a field through a relation. A field through `belongs_to` is
//! read with a join (see `order_by_related_value`); one through `has_one`,
//! `has_many` or `via` has no column to order by, and is an error rather than
//! an ordering that has no effect.

use crate::prelude::*;
use toasty::Db;
use toasty::stmt::{List, OrderBy, Query};

#[derive(Debug, toasty::Model)]
struct User {
    #[key]
    #[auto]
    id: uuid::Uuid,

    name: String,

    #[has_one]
    profile: toasty::Deferred<Option<Profile>>,

    #[has_many]
    posts: toasty::Deferred<Vec<Post>>,

    #[has_many(via = posts.topic)]
    topics: toasty::Deferred<Vec<Topic>>,

    #[has_many(via = posts.title)]
    titles: toasty::Deferred<Vec<String>>,
}

#[derive(Debug, toasty::Model)]
struct Profile {
    #[key]
    #[auto]
    id: uuid::Uuid,

    score: i64,

    #[unique]
    user_id: uuid::Uuid,

    #[belongs_to(key = user_id, references = id)]
    user: toasty::Deferred<User>,
}

#[derive(Debug, toasty::Model)]
struct Post {
    #[key]
    #[auto]
    id: uuid::Uuid,

    title: String,

    #[index]
    user_id: uuid::Uuid,

    #[belongs_to(key = user_id, references = id)]
    user: toasty::Deferred<User>,

    #[index]
    topic_id: uuid::Uuid,

    #[belongs_to(key = topic_id, references = id)]
    topic: toasty::Deferred<Topic>,
}

#[derive(Debug, toasty::Model)]
struct Topic {
    #[key]
    #[auto]
    id: uuid::Uuid,

    label: String,

    #[has_many]
    posts: toasty::Deferred<Vec<Post>>,
}

/// `ann`, `bob` and `cid`, each with a profile, a post and the post's topic.
/// The related values sort the users as `bob`, `cid`, `ann`.
async fn setup(test: &mut Test) -> Result<Db> {
    let mut db = test.setup_db(models!(User, Profile, Post, Topic)).await;

    for (name, rank) in [("ann", 3_i64), ("bob", 1), ("cid", 2)] {
        let user = User::create().name(name).exec(&mut db).await?;
        Profile::create()
            .score(rank)
            .user(&user)
            .exec(&mut db)
            .await?;
        let topic = Topic::create()
            .label(format!("topic {rank}"))
            .exec(&mut db)
            .await?;
        Post::create()
            .title(format!("post {rank}"))
            .user(&user)
            .topic(&topic)
            .exec(&mut db)
            .await?;
    }

    Ok(db)
}

/// Asserts that ordering the users by `order` is refused before a statement
/// runs, and that the error names the relation and the way to do it.
async fn assert_refused(
    test: &Test,
    db: &mut Db,
    relation: &str,
    order: impl Into<OrderBy>,
) -> Result<()> {
    let order = order.into();
    test.log().clear();

    for users in [
        User::all().order_by(order.clone()),
        User::all().order_by(order).limit(1),
    ] {
        let err = assert_err!(users.exec(db).await);
        assert!(err.is_unsupported_feature(), "{err}");
        let message = err.to_string();
        assert!(message.contains(&format!("`{relation}`")), "{message}");
        assert!(message.contains("Query::value_for"), "{message}");
    }

    assert!(test.log().is_empty());
    Ok(())
}

#[driver_test(requires(sql))]
pub async fn order_by_a_has_one_field_is_an_error(test: &mut Test) -> Result<()> {
    let mut db = setup(test).await?;

    let score = || User::fields().profile().score();
    assert_refused(test, &mut db, "profile", score().asc()).await?;
    assert_refused(test, &mut db, "profile", score().desc().nulls_last()).await?;
    // Not only as the first key.
    let order = (User::fields().name().asc(), score().asc());
    assert_refused(test, &mut db, "profile", order).await?;

    // The way the error names.
    let score = Query::<List<Profile>>::all().value_for(
        Profile::fields().score(),
        Profile::fields().user_id(),
        User::fields().id(),
    );
    let users: Vec<User> = User::all().order_by(score.asc()).exec(&mut db).await?;
    let names: Vec<_> = users.iter().map(|user| user.name.as_str()).collect();
    assert_eq!(names, ["bob", "cid", "ann"]);

    Ok(())
}

#[driver_test(requires(sql))]
pub async fn order_by_a_has_many_field_is_an_error(test: &mut Test) -> Result<()> {
    let mut db = setup(test).await?;

    assert_refused(test, &mut db, "posts", User::fields().posts().title().asc()).await
}

#[driver_test(requires(sql))]
pub async fn order_by_a_via_field_is_an_error(test: &mut Test) -> Result<()> {
    let mut db = setup(test).await?;

    let label = User::fields().topics().label().desc();
    assert_refused(test, &mut db, "topics", label).await?;
    // A `via` ending at a field is the ordering's whole path.
    assert_refused(test, &mut db, "titles", User::fields().titles().asc()).await
}

/// Through a `belongs_to` first, and in the ordering of an include.
#[driver_test(requires(sql))]
pub async fn order_by_a_has_one_field_of_a_parent_is_an_error(test: &mut Test) -> Result<()> {
    let mut db = setup(test).await?;

    let score = || Post::fields().user().profile().score().asc();

    let err = assert_err!(Post::all().order_by(score()).exec(&mut db).await);
    assert!(err.is_unsupported_feature(), "{err}");

    let err = assert_err!(
        User::all()
            .include(User::fields().posts().order_by(score()))
            .exec(&mut db)
            .await
    );
    assert!(err.is_unsupported_feature(), "{err}");

    // A predicate on the same path is a value of the row, and orders it.
    let posts: Vec<Post> = Post::all()
        .order_by((
            Post::fields().user().profile().score().gt(2).desc(),
            Post::fields().title().asc(),
        ))
        .exec(&mut db)
        .await?;
    let titles: Vec<_> = posts.iter().map(|post| post.title.as_str()).collect();
    assert_eq!(titles, ["post 3", "post 1", "post 2"]);

    Ok(())
}

/// The ordering of a limited delete picks the rows it removes, and only the
/// model's own fields can: a related record's field is an error, through
/// `belongs_to` too, and removes nothing.
#[driver_test(requires(and(sql, bounded_delete)))]
pub async fn delete_ordered_by_a_relation_field_is_an_error(test: &mut Test) -> Result<()> {
    let mut db = setup(test).await?;

    for order in [
        Post::fields().user().profile().score().asc(),
        Post::fields().user().name().desc(),
    ] {
        test.log().clear();
        let err = assert_err!(
            Post::all()
                .order_by(order)
                .limit(1)
                .delete()
                .exec(&mut db)
                .await
        );
        assert!(err.is_unsupported_feature(), "{err}");
        assert!(err.to_string().contains("own fields"), "{err}");
        assert!(test.log().is_empty());
    }

    Post::all()
        .order_by(Post::fields().title().desc())
        .limit(1)
        .delete()
        .exec(&mut db)
        .await?;

    let posts: Vec<Post> = Post::all()
        .order_by(Post::fields().title().asc())
        .exec(&mut db)
        .await?;
    let titles: Vec<_> = posts.iter().map(|post| post.title.as_str()).collect();
    assert_eq!(titles, ["post 1", "post 2"]);

    Ok(())
}
