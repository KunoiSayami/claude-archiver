use crate::types::StatsRow;

pub fn print_table(rows: &[StatsRow]) {
    let width = rows
        .iter()
        .map(|r| r.key().len())
        .max()
        .unwrap_or(0)
        .max("TOTAL".len());

    println!(
        "{:<width$}  {:>9}  {:>12}  {:>14}  {:>16}  {:>12}",
        "", "responses", "input", "cache_create", "cache_read", "output"
    );
    let mut total = [0i64; 5];
    for r in rows {
        let (key, responses, input, cc, cr, output) = (
            r.key(),
            r.responses(),
            r.input(),
            r.cache_creation(),
            r.cache_read(),
            r.output(),
        );
        println!("{key:<width$}  {responses:>9}  {input:>12}  {cc:>14}  {cr:>16}  {output:>12}");
        for (t, v) in total.iter_mut().zip([responses, input, cc, cr, output]) {
            *t += v;
        }
    }
    let [responses, input, cc, cr, output] = total;
    println!(
        "{:<width$}  {responses:>9}  {input:>12}  {cc:>14}  {cr:>16}  {output:>12}",
        "TOTAL"
    );
}
