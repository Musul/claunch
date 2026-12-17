//! Icono del ejecutable en Windows: enlaza `assets/claunch.res`, el recurso ya
//! compilado y versionado (lo genera `assets/icono.ps1`), para no depender de
//! `rc.exe` (no está en el PATH ni en la CI) ni de crates nuevos.
//!
//! Se decide por el objetivo (`CARGO_CFG_TARGET_*`), no por el sistema que
//! compila: en Linux, musl o un Windows con otro enlazador no hace nada.

use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/claunch.res");
    let target = |key: &str| std::env::var(key).unwrap_or_default();
    // Solo `link.exe` de MSVC acepta un `.res` como entrada.
    if target("CARGO_CFG_TARGET_OS") != "windows" || target("CARGO_CFG_TARGET_ENV") != "msvc" {
        return;
    }
    let (Some(dir), Some(out)) = (
        std::env::var_os("CARGO_MANIFEST_DIR"),
        std::env::var_os("OUT_DIR"),
    ) else {
        return;
    };
    let res = Path::new(&dir).join("assets").join("claunch.res");
    if !res.is_file() {
        println!(
            "cargo:warning=no encuentro {}: el ejecutable saldrá sin icono",
            res.display()
        );
        return;
    }
    // Se enlaza una copia dentro de OUT_DIR y no el archivo del checkout: Cargo reutiliza
    // esta salida cuando el mismo paquete se compila desde otra carpeta con el mismo
    // target (el hash no depende de la ruta y `rerun-if-changed` solo mira fechas), y una
    // ruta absoluta al checkout que la generó acaba en LNK1181 si esa carpeta desaparece.
    // Las rutas bajo OUT_DIR, en cambio, Cargo las recoloca si el target se mueve.
    let copy = Path::new(&out).join("claunch.res");
    match std::fs::copy(&res, &copy) {
        // `-bins`: solo al enlazar ejecutables (también el de las pruebas, donde no estorba).
        Ok(_) => println!("cargo:rustc-link-arg-bins={}", copy.display()),
        Err(e) => println!(
            "cargo:warning=no pude copiar {} a OUT_DIR ({e}): el ejecutable saldrá sin icono",
            res.display()
        ),
    }
}
