use super::{Assessment, Component, Error, Money, add, narrow};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credit<C> {
    pub net: Money<C>,
    pub tax: Money<C>,
    pub gross: Money<C>,
    pub components: Vec<Component<C>>,
}

impl<C: Copy + Eq> Assessment<C> {
    /// Credit the next quantity interval on the original settled sale.
    /// The application must persist the cumulative quantity and prevent replay.
    pub fn credit(&self, previous: u64, through: u64, total: u64) -> Result<Credit<C>, Error> {
        if previous >= through || through > total {
            return Err(Error::CreditRange);
        }
        let currency = self.net.currency;
        let share = |amount: Money<C>| {
            if amount.currency != currency {
                return Err(Error::Currency);
            }
            if amount.minor < 0 {
                return Err(Error::Amount);
            }
            let divisor = i128::from(total);
            let cumulative =
                |units: u64| (i128::from(amount.minor) * i128::from(units) + divisor / 2) / divisor;
            narrow(cumulative(previous) - cumulative(through))
        };
        let cash = |v| Money::from_minor(v, currency);
        let net = share(self.net)?;
        let mut tax = 0;
        let mut components = Vec::new();
        for part in &self.components {
            let amount = share(part.amount)?;
            tax = add(tax, amount)?;
            components.push(Component {
                rate: part.rate.clone(),
                amount: cash(amount),
            });
        }
        Ok(Credit {
            net: cash(net),
            tax: cash(tax),
            gross: cash(add(net, tax)?),
            components,
        })
    }
}
