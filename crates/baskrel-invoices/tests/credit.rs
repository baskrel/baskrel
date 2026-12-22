use baskrel_invoices::credit::{Allocation, Balance, Error};

fn line(id: u64, units: u64, net: i64, a: i64, b: i64) -> Allocation {
    Allocation {
        line: id,
        units,
        net,
        taxes: [(7, a), (8, b)].into(),
        gross: net + a + b,
    }
}

#[test]
fn allocated_cents_are_exhausted_once_across_partial_and_final_notes() {
    let mut balance = Balance::new(&[line(1, 3, 999, 50, 100), line(2, 1, 100, 0, 0)]).unwrap();
    let note = balance
        .credit(3, &[line(1, 1, 333, 17, 33)], 766, 866)
        .unwrap();
    assert_eq!((note.net, note.taxes[&7], note.gross), (333, 17, 383));
    assert_eq!(
        balance.credit(3, &[line(1, 1, 333, 17, 33)], 433, 483),
        Err(Error::Stale)
    );
    let note = balance
        .credit(4, &[line(1, 2, 666, 33, 67), line(2, 1, 100, 0, 0)], 0, 0)
        .unwrap();
    assert_eq!(note.gross, 866);
    assert!(balance.credit(5, &[line(2, 1, 100, 0, 0)], 0, 0).is_err());
}

#[test]
fn matching_gross_cannot_hide_wrong_tax_line_or_partial_application() {
    let rows = [line(1, 1, 500, 25, 50), line(2, 1, 100, 5, 10)];
    let mut balance = Balance::new(&rows).unwrap();
    assert!(
        balance
            .credit(1, &[rows[0].clone(), line(2, 1, 100, 4, 11)], 0, 0)
            .is_err()
    );
    assert!(
        balance
            .credit(1, &[line(1, 1, 500, 25, 49)], 100, 116)
            .is_err()
    );
    assert!(balance.credit(1, &rows, 0, 1).is_err());
    assert!(
        balance
            .credit(1, &[rows[1].clone(), rows[1].clone()], 400, 460)
            .is_err()
    );
    assert_eq!(balance.credit(1, &rows, 0, 0).unwrap().gross, 690);
}

#[test]
fn invalid_and_overflowing_originals_do_not_create_open_credit() {
    let l = line(1, 1, 100, 0, 0);
    assert!(Balance::new(&[l.clone(), l]).is_err());
    assert!(Balance::new(&[line(2, 1, 500, -10, 20)]).is_err());
    assert!(Balance::new(&[line(1, 1, i64::MAX, 0, 0), line(2, 1, 1, 0, 0)]).is_err());
}
