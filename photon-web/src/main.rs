use std::env;
use std::fs;
use std::io;

fn main() -> io::Result<()> {
    let args: Vec<String> = env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: photon-web c|d input output");
        return Ok(());
    }
    if args[1] == "c" {
        let data = fs::read(&args[2])?;
        let out = photon_web::compress(&data);
        fs::write(&args[3], &out)?;
        eprintln!(
            "{} -> {} ({:.2}%)",
            data.len(),
            out.len(),
            out.len() as f64 * 100.0 / data.len() as f64
        );
    } else {
        let data = fs::read(&args[2])?;
        let out = photon_web::decompress(&data).map_err(|e| {
            io::Error::new(io::ErrorKind::InvalidData, format!("{e:?}"))
        })?;
        fs::write(&args[3], &out)?;
    }
    Ok(())
}
