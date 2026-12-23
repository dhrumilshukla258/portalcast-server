// A viewer's preferences are one JSON value that both programs change, each its own part of it. A change is one
// transaction, begun as a writer, and reads the value inside it: what the other program (rust/crates/accounts/src/viewer_writes.rs does
// the same) or another device saved a moment before is still there afterwards.

import { Transaction } from "sequelize";
import { User } from "@/models/User";

type Preferences = NonNullable<User["preferences"]>;

/** Merges into the stored value what `change` makes of it. null: there is no such account, or `may` refuses it. */
export function changePreferences(userId: number, change: (now: Preferences) => Partial<Preferences>, may: (user: User) => boolean = () => true): Promise<Preferences | null> {
  return User.sequelize!.transaction({ type: Transaction.TYPES.IMMEDIATE }, async (transaction) => {
    const user = await User.findByPk(userId, { transaction });
    if (!user || !may(user)) return null;
    const now = user.preferences || {};
    user.preferences = { ...now, ...change(now) };
    // Sequelize sees no change inside a JSON column by itself.
    user.changed("preferences", true);
    await user.save({ transaction });
    return user.preferences;
  });
}
