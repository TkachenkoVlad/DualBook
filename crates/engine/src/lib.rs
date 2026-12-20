//! The desktop and command-line clients share the [`Books`] interface.
//! [`real::RealBooks`] rebuilds the journals from evidence. [`standin::StandIn`]
//! supplies fixed sample figures for exploring the screens without a sync.

use dualbook_types::{
    AdjustmentInput, AiView, Answer, CloseView, CompanyEdit, HandJournalInput, LockSign, NewWallet,
    ReportsRequest, ReportsView, SetupView, UserError,
};

pub mod export;
pub mod real;
pub mod standin;

/// What the front ends can ask of the books.
pub trait Books: Send {
    /// The Setup screen.
    fn setup_view(&self) -> SetupView;
    /// Fetches new chain data and prices, then recomputes. The real engine
    /// starts the sync in the background and returns at once; the setup view
    /// shows its progress.
    fn sync(&mut self) -> Result<SetupView, UserError>;
    /// Adds a wallet after checking the address on chain.
    fn add_wallet(&mut self, wallet: NewWallet) -> Result<SetupView, UserError>;
    /// Removes a wallet from the books (kept in the evidence file as a dated
    /// decision, like the adding).
    fn remove_wallet(&mut self, address: String) -> Result<SetupView, UserError>;
    /// Checks an Etherscan key with one call and keeps it for this session.
    /// Storing it (a file only the user can read) is the front end's job.
    fn set_etherscan_key(&mut self, key: String) -> Result<SetupView, UserError>;
    /// Changes the company settings, kept in the evidence file as a dated
    /// decision; refused once a period is locked.
    fn set_company(&mut self, edit: CompanyEdit) -> Result<SetupView, UserError>;
    /// The name the user's decisions are recorded under.
    fn set_user_name(&mut self, name: String) -> Result<SetupView, UserError>;
    /// The AI decisions screen.
    fn ai_view(&self) -> AiView;
    /// Answers one question; refused without a reason when the answer differs
    /// from the most likely type, or once the period is locked.
    fn answer(&mut self, answer: Answer) -> Result<AiView, UserError>;
    /// Enters, replaces or takes out the owner's journal by hand for a
    /// transaction answered with no rule in the Lite version; refused once
    /// the period is locked, without the name on Setup or a reason, or when
    /// its lines don't come to what the transaction leaves in suspense.
    fn journal_by_hand(&mut self, input: HandJournalInput) -> Result<AiView, UserError>;
    /// The Reports screen, for one basis and currency.
    fn reports_view(&self, request: ReportsRequest) -> Result<ReportsView, UserError>;
    /// The Close screen.
    fn close_view(&self) -> CloseView;
    /// Locks the period in the names given; refused while any close check
    /// fails.
    fn lock(&mut self, sign: LockSign) -> Result<CloseView, UserError>;
    /// Records, under the reviewer's own name, that they reviewed the close
    /// pack as it stands now; the lock names a reviewer only on such a mark.
    fn review(&mut self, by: String) -> Result<CloseView, UserError>;
    /// Posts an adjustment journal after the lock, numbered on from the
    /// locked journals.
    fn adjust(&mut self, input: AdjustmentInput) -> Result<CloseView, UserError>;
    /// Writes the report pack as one HTML file and says where.
    fn export_report(&self) -> Result<String, UserError> {
        Err(UserError::new(
            "The stand-in engine's sample figures aren't exported: sync real books first.",
        ))
    }
}
