fn main() {
    println!("{:?}", dotenvy::dotenv());
    println!("{:?}", std::env::var("BOT_RPC_URL"));
}
