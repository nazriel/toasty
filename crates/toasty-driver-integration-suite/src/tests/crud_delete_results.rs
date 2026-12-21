//! What a query delete reports about the records it removed:
//! `.delete().affected_count()` and `.delete().returning::<M>()`.

use crate::prelude::*;

use toasty_core::{
    driver::{Operation, Rows},
    stmt::Statement,
};

#[derive(Debug, toasty::Model)]
struct Item {
    #[key]
    id: i64,

    #[index]
    name: String,

    status: String,
}

async fn create_items(db: &mut toasty::Db, items: &[(i64, &str, &str)]) -> Result<()> {
    for &(id, name, status) in items {
        Item::create()
            .id(id)
            .name(name)
            .status(status)
            .exec(&mut *db)
            .await?;
    }
    Ok(())
}

fn ids(items: &[Item]) -> Vec<i64> {
    let mut ids: Vec<_> = items.iter().map(|item| item.id).collect();
    ids.sort();
    ids
}

/// `affected_count` on a delete reports the number of records removed, in
/// one statement that reads no column back: the driver's affected-row count.
#[driver_test(requires(delete_count))]
pub async fn delete_affected_count_returns_the_number_removed(t: &mut Test) -> Result<()> {
    let mut db = t.setup_db(models!(Item)).await;
    create_items(&mut db, &[(1, "a", "x"), (2, "a", "x"), (3, "b", "x")]).await?;

    t.log().clear();
    let removed = Item::filter_by_name("a")
        .delete()
        .affected_count()
        .exec(&mut db)
        .await?;
    assert_eq!(removed, 2);

    let (op, resp) = t.log().pop();
    assert_struct!(op, Operation::QuerySql({
        stmt: Statement::Delete({ returning: None }),
    }));
    assert_struct!(resp, { values: Rows::Count(2) });
    assert!(t.log().is_empty());

    let left = Item::all().exec(&mut db).await?;
    assert_eq!(ids(&left), [3]);

    Ok(())
}

/// The count is what the delete removed, not what matched before it: a second
/// delete with the same filter removes nothing.
#[driver_test(requires(delete_count))]
pub async fn delete_affected_count_returns_zero_when_nothing_matches(t: &mut Test) -> Result<()> {
    let mut db = t.setup_db(models!(Item)).await;
    create_items(&mut db, &[(1, "a", "x")]).await?;

    assert_eq!(
        Item::filter_by_name("a")
            .delete()
            .affected_count()
            .exec(&mut db)
            .await?,
        1
    );
    assert_eq!(
        Item::filter_by_name("a")
            .delete()
            .affected_count()
            .exec(&mut db)
            .await?,
        0
    );
    assert_eq!(
        Item::filter_by_name("zzz")
            .delete()
            .affected_count()
            .exec(&mut db)
            .await?,
        0
    );

    Ok(())
}

/// `returning` on a delete returns the removed records with the values they
/// had, from one `DELETE ... RETURNING`.
#[driver_test(requires(returning_from_delete))]
pub async fn delete_returning_returns_the_removed_records(t: &mut Test) -> Result<()> {
    let mut db = t.setup_db(models!(Item)).await;
    create_items(
        &mut db,
        &[(1, "a", "old"), (2, "a", "older"), (3, "b", "x")],
    )
    .await?;

    t.log().clear();
    let removed: Vec<Item> = Item::filter_by_name("a")
        .delete()
        .returning::<Item>()
        .exec(&mut db)
        .await?;

    assert_eq!(ids(&removed), [1, 2]);
    let mut statuses: Vec<_> = removed.iter().map(|item| item.status.as_str()).collect();
    statuses.sort();
    assert_eq!(statuses, ["old", "older"]);
    assert!(removed.iter().all(|item| item.name == "a"));

    let (op, _) = t.log().pop();
    assert_struct!(op, Operation::QuerySql({
        stmt: Statement::Delete({ returning: Some(_) }),
    }));
    assert!(t.log().is_empty());

    let left = Item::all().exec(&mut db).await?;
    assert_eq!(ids(&left), [3]);

    Ok(())
}

/// A delete that removes nothing returns no records.
#[driver_test(requires(returning_from_delete))]
pub async fn delete_returning_is_empty_when_nothing_matches(t: &mut Test) -> Result<()> {
    let mut db = t.setup_db(models!(Item)).await;
    create_items(&mut db, &[(1, "a", "x")]).await?;

    let removed: Vec<Item> = Item::filter_by_name("zzz")
        .delete()
        .returning::<Item>()
        .exec(&mut db)
        .await?;
    assert!(removed.is_empty());
    assert_eq!(Item::all().exec(&mut db).await?.len(), 1);

    Ok(())
}

/// Without `DELETE ... RETURNING` the records form is refused before anything
/// is removed; the count form still works.
#[driver_test(requires(and(sql, not(returning_from_delete))))]
pub async fn delete_returning_is_unsupported_without_delete_returning(t: &mut Test) -> Result<()> {
    let mut db = t.setup_db(models!(Item)).await;
    create_items(&mut db, &[(1, "a", "x")]).await?;

    let error = Item::filter_by_name("a")
        .delete()
        .returning::<Item>()
        .exec(&mut db)
        .await
        .unwrap_err();
    assert!(error.is_unsupported_feature(), "unexpected error: {error}");
    assert_eq!(Item::all().exec(&mut db).await?.len(), 1);

    assert_eq!(
        Item::filter_by_name("a")
            .delete()
            .affected_count()
            .exec(&mut db)
            .await?,
        1
    );

    Ok(())
}

/// Naming a model other than the one the delete removes panics while the
/// statement is built, so nothing is removed.
#[driver_test(requires(sql))]
pub async fn delete_returning_rejects_another_model(t: &mut Test) -> Result<()> {
    #[derive(Debug, toasty::Model)]
    struct Other {
        #[key]
        id: i64,
    }

    let mut db = t.setup_db(models!(Item, Other)).await;
    create_items(&mut db, &[(1, "a", "x")]).await?;

    let built =
        std::panic::catch_unwind(|| Item::filter_by_name("a").delete().returning::<Other>());
    assert!(built.is_err(), "expected a panic for another model");
    assert_eq!(Item::all().exec(&mut db).await?.len(), 1);

    Ok(())
}

/// Inside a transaction, the count and the records are the transaction's
/// view: they see its own uncommitted writes, and a rollback undoes the
/// delete.
#[driver_test(requires(and(delete_count, returning_from_delete)))]
pub async fn delete_results_are_the_transactions_view(t: &mut Test) -> Result<()> {
    let mut db = t.setup_db(models!(Item)).await;
    create_items(&mut db, &[(1, "a", "x"), (2, "a", "x")]).await?;

    let mut tx = db.transaction().await?;

    // Seen only inside the transaction: record 2 leaves the filter.
    Item::filter_by_id(2)
        .update()
        .name("b")
        .exec(&mut tx)
        .await?;

    let removed: Vec<Item> = Item::filter_by_name("a")
        .delete()
        .returning::<Item>()
        .exec(&mut tx)
        .await?;
    assert_eq!(ids(&removed), [1]);

    assert_eq!(
        Item::filter_by_name("b")
            .delete()
            .affected_count()
            .exec(&mut tx)
            .await?,
        1
    );

    tx.rollback().await?;

    let all = Item::all().exec(&mut db).await?;
    assert_eq!(ids(&all), [1, 2]);
    assert!(all.iter().all(|item| item.name == "a"));

    Ok(())
}

/// A bounded delete returns the records it removed: the bound is legalized
/// into a primary-key subquery and `RETURNING` reads the removed rows.
#[driver_test(
    requires(and(bounded_delete, returning_from_delete)),
    scenario(crate::scenarios::user_with_age)
)]
pub async fn bounded_delete_returning_returns_the_removed_records(t: &mut Test) -> Result<()> {
    let mut db = setup(t).await;
    (0..5)
        .fold(User::create_many(), |c, age| {
            c.item(User::create().name("user").age(age))
        })
        .exec(&mut db)
        .await?;

    t.log().clear();
    let removed: Vec<User> = User::filter(User::fields().age().ge(1))
        .order_by(User::fields().age().asc())
        .limit(2)
        .delete()
        .returning::<User>()
        .exec(&mut db)
        .await?;

    let (op, _) = t.log().pop();
    assert_struct!(op, Operation::QuerySql({
        stmt: Statement::Delete({ returning: Some(_) }),
    }));
    assert!(t.log().is_empty());

    let mut ages: Vec<_> = removed.iter().map(|user| user.age).collect();
    ages.sort();
    assert_eq!(ages, [1, 2]);

    let mut left: Vec<_> = User::all()
        .exec(&mut db)
        .await?
        .into_iter()
        .map(|user| user.age)
        .collect();
    left.sort();
    assert_eq!(left, [0, 3, 4]);

    Ok(())
}

// The fork counts every unbounded delete, also the shapes a bounded delete
// rejects: the count is the number of records of the target model the delete
// removed, read from the driver's affected-row count of its DELETE.

/// A delete that cascades to `has_many` children counts the parents it
/// removed, not the children.
#[driver_test(
    id(ID),
    requires(delete_count),
    scenario(crate::scenarios::has_many_belongs_to)
)]
pub async fn delete_affected_count_counts_a_cascading_delete(t: &mut Test) -> Result<()> {
    let mut db = setup(t).await;
    for (name, todos) in [("Alice", 2), ("Alice", 1), ("Bob", 1)] {
        let user = User::create().name(name).exec(&mut db).await?;
        for n in 0..todos {
            Todo::create()
                .title(format!("{name} {n}"))
                .user(&user)
                .exec(&mut db)
                .await?;
        }
    }

    t.log().clear();
    let removed = User::filter_by_name("Alice")
        .delete()
        .affected_count()
        .exec(&mut db)
        .await?;
    assert_eq!(removed, 2);

    // The cascade runs in a transaction. Its last statement, the users'
    // DELETE, reads no column back: the count is its affected-row count.
    assert_struct!(t.log().pop_last_op(), Operation::Transaction(_));
    let (op, resp) = t.log().pop_last();
    assert_struct!(op, Operation::QuerySql({
        stmt: Statement::Delete({ returning: None }),
    }));
    assert_struct!(resp, { values: Rows::Count(2) });

    assert_struct!(User::all().exec(&mut db).await?, [{ name: "Bob" }]);
    assert_struct!(Todo::all().exec(&mut db).await?, [{ title: "Bob 0" }]);
    Ok(())
}

/// A delete whose filter traverses a relation counts the records it removed.
#[driver_test(
    id(ID),
    requires(delete_count),
    scenario(crate::scenarios::has_many_belongs_to)
)]
pub async fn delete_affected_count_counts_a_relation_filter(t: &mut Test) -> Result<()> {
    let mut db = setup(t).await;
    let alice = User::create().name("Alice").exec(&mut db).await?;
    let bob = User::create().name("Bob").exec(&mut db).await?;
    for (user, title) in [(&alice, "one"), (&alice, "two"), (&bob, "three")] {
        Todo::create().title(title).user(user).exec(&mut db).await?;
    }

    let removed = Todo::filter(Todo::fields().user().name().eq("Alice"))
        .delete()
        .affected_count()
        .exec(&mut db)
        .await?;
    assert_eq!(removed, 2);

    let removed = Todo::filter(Todo::fields().user().name().eq("Alice"))
        .delete()
        .affected_count()
        .exec(&mut db)
        .await?;
    assert_eq!(removed, 0);

    assert_struct!(Todo::all().exec(&mut db).await?, [{ title: "three" }]);
    Ok(())
}

/// A delete scoped to a relation (`user.todos().delete()`) counts the
/// records it removed.
#[driver_test(
    id(ID),
    requires(delete_count),
    scenario(crate::scenarios::has_many_belongs_to)
)]
pub async fn delete_affected_count_counts_a_scoped_delete(t: &mut Test) -> Result<()> {
    let mut db = setup(t).await;
    let alice = User::create().name("Alice").exec(&mut db).await?;
    let bob = User::create().name("Bob").exec(&mut db).await?;
    for (user, title) in [(&alice, "one"), (&alice, "two"), (&bob, "three")] {
        Todo::create().title(title).user(user).exec(&mut db).await?;
    }

    let removed = alice
        .todos()
        .delete()
        .affected_count()
        .exec(&mut db)
        .await?;
    assert_eq!(removed, 2);

    assert_struct!(Todo::all().exec(&mut db).await?, [{ title: "three" }]);
    Ok(())
}

/// A delete with a condition (a versioned record's instance delete) counts
/// the record it removed, and still fails when the condition does not hold.
#[driver_test(requires(delete_count), scenario(crate::scenarios::versioned_item))]
pub async fn delete_affected_count_counts_a_conditional_delete(t: &mut Test) -> Result<()> {
    let mut db = setup(t).await;

    let item = toasty::create!(Item { name: "fresh" })
        .exec(&mut db)
        .await?;
    let id = item.id;
    let removed = item.delete().affected_count().exec(&mut db).await?;
    assert_eq!(removed, 1);
    assert!(Item::filter_by_id(id).get(&mut db).await.is_err());

    let mut item = toasty::create!(Item { name: "stale" })
        .exec(&mut db)
        .await?;
    let stale = Item::filter_by_id(item.id).get(&mut db).await?;
    item.update().name("updated").exec(&mut db).await?;

    let error = stale
        .delete()
        .affected_count()
        .exec(&mut db)
        .await
        .unwrap_err();
    assert!(error.is_condition_failed(), "unexpected error: {error}");
    assert_struct!(Item::all().exec(&mut db).await?, [{ name: "updated" }]);
    Ok(())
}

/// A delete that cascades to `has_many` children returns the records of the
/// target model it removed, not the children, and the children are gone.
#[driver_test(
    id(ID),
    requires(returning_from_delete),
    scenario(crate::scenarios::has_many_belongs_to)
)]
pub async fn delete_returning_a_cascading_delete(t: &mut Test) -> Result<()> {
    let mut db = setup(t).await;
    for (name, todos) in [("Alice", 2), ("Alice", 1), ("Bob", 1)] {
        let user = User::create().name(name).exec(&mut db).await?;
        for n in 0..todos {
            Todo::create()
                .title(format!("{name} {n}"))
                .user(&user)
                .exec(&mut db)
                .await?;
        }
    }

    let removed = User::filter_by_name("Alice")
        .delete()
        .returning::<User>()
        .exec(&mut db)
        .await?;
    assert_struct!(removed, [{ name: "Alice" }, { name: "Alice" }]);

    assert_struct!(User::all().exec(&mut db).await?, [{ name: "Bob" }]);
    assert_struct!(Todo::all().exec(&mut db).await?, [{ title: "Bob 0" }]);
    Ok(())
}

/// A delete with a condition (a versioned record's instance delete) returns
/// the record it removed, and still fails when the condition does not hold.
#[driver_test(
    requires(returning_from_delete),
    scenario(crate::scenarios::versioned_item)
)]
pub async fn delete_returning_a_conditional_delete(t: &mut Test) -> Result<()> {
    let mut db = setup(t).await;

    let item = toasty::create!(Item { name: "fresh" })
        .exec(&mut db)
        .await?;
    let id = item.id;
    t.log().clear();
    let removed = item.delete().returning::<Item>().exec(&mut db).await?;
    assert_struct!(removed, [{ name: "fresh", version: 1 }]);

    // PostgreSQL runs the conditional delete as one CTE statement; SQLite as
    // a read-modify-write transaction. Either way the DELETE itself carries
    // the RETURNING clause.
    let mut ops = vec![];
    while !t.log().is_empty() {
        ops.push(t.log().pop_op());
    }
    let read_modify_write = ops.iter().any(|op| matches!(op, Operation::Transaction(_)));
    assert_eq!(read_modify_write, !t.capability().cte_with_update);
    let returning_delete = ops.iter().any(|op| {
        matches!(op, Operation::QuerySql(query) if matches!(
            &query.stmt,
            Statement::Delete(delete) if delete.returning.is_some()
        ))
    });
    let cte = ops.iter().any(
        |op| matches!(op, Operation::QuerySql(query) if matches!(&query.stmt, Statement::Query(_))),
    );
    if read_modify_write {
        assert!(returning_delete, "ops={ops:#?}");
    } else {
        assert!(cte, "ops={ops:#?}");
    }
    assert!(Item::filter_by_id(id).get(&mut db).await.is_err());

    let mut item = toasty::create!(Item { name: "stale" })
        .exec(&mut db)
        .await?;
    let stale = Item::filter_by_id(item.id).get(&mut db).await?;
    item.update().name("updated").exec(&mut db).await?;

    let error = stale
        .delete()
        .returning::<Item>()
        .exec(&mut db)
        .await
        .unwrap_err();
    assert!(error.is_condition_failed(), "unexpected error: {error}");
    assert_struct!(Item::all().exec(&mut db).await?, [{ name: "updated" }]);
    Ok(())
}
