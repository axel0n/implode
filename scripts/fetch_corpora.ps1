# Fetch and prepare standard compression corpora for implode benchmarks.
# Run from repo root: pwsh -File scripts/fetch_corpora.ps1

$ErrorActionPreference = "Stop"
$ROOT = (Join-Path $PSScriptRoot "..")
$CORPUS_DIR = Join-Path $ROOT "corpus"
$TMP_DIR = [System.IO.Path]::GetTempPath()
$WORK_DIR = Join-Path $TMP_DIR "implode_corpus_$([Guid]::NewGuid())"
New-Item -ItemType Directory -Force -Path $WORK_DIR | Out-Null

Write-Host "Working in $WORK_DIR"
Set-Location $WORK_DIR

function Make-Blob {
    param([string]$Name, [string]$SrcDir)
    $DstDir = Join-Path $CORPUS_DIR $Name
    $DstFile = Join-Path $DstDir "all.bin"
    New-Item -ItemType Directory -Force -Path $DstDir | Out-Null
    Write-Host "  Creating $DstFile from $SrcDir..."
    Get-ChildItem $SrcDir -File | Sort-Object Name | ForEach-Object {
        Get-Content $_ -Raw -Encoding Byte | Add-Content $DstFile -Encoding Byte
    }
    $sz = (Get-Item $DstFile).Length
    Write-Host ("  {0}: {1} bytes" -f $Name, $sz)
}

# ============ SILESIA CORPUS ============
function Fetch-Silesia {
    Write-Host "=== Fetching Silesia Corpus ==="
    $url = "http://sun.aei.polsl.pl/~sdeor/corpus/silesia.zip"
    try {
        Invoke-WebRequest -Uri $url -OutFile "silesia.zip" -UseBasicParsing
        Expand-Archive -Path "silesia.zip" -DestinationPath "silesia" -Force
        Get-ChildItem "silesia" -File | ForEach-Object {
            $base = $_.Name
            $DstDir = Join-Path $CORPUS_DIR "silesia-$base"
            New-Item -ItemType Directory -Force -Path $DstDir | Out-Null
            Copy-Item $_.FullName (Join-Path $DstDir "all.bin") -Force
            Write-Host "  silesia-${base}: $($_.Length) bytes"
        }
    } catch {
        Write-Warning "Silesia download failed: $_"
    }
}

# ============ ENWIK8 ============
function Fetch-Enwik8 {
    Write-Host "=== Fetching enwik8 ==="
    $url = "http://mattmahoney.net/dc/enwik8.zip"
    try {
        Invoke-WebRequest -Uri $url -OutFile "enwik8.zip" -UseBasicParsing
        Expand-Archive -Path "enwik8.zip" -DestinationPath "enwik8" -Force
        $DstDir = Join-Path $CORPUS_DIR "enwik8"
        New-Item -ItemType Directory -Force -Path $DstDir | Out-Null
        Move-Item (Join-Path "enwik8" "enwik8") (Join-Path $DstDir "all.bin") -Force
        Write-Host "  enwik8: $((Get-Item (Join-Path $DstDir "all.bin")).Length) bytes"
    } catch {
        Write-Warning "enwik8 download failed: $_"
    }
}

# ============ CALGARY CORPUS ============
function Fetch-Calgary {
    Write-Host "=== Fetching Calgary Corpus ==="
    $url = "https://corpus.canterbury.ac.nz/resources/calgary.zip"
    try {
        Invoke-WebRequest -Uri $url -OutFile "calgary.zip" -UseBasicParsing
        Expand-Archive -Path "calgary.zip" -DestinationPath "calgary" -Force
        Get-ChildItem "calgary" -File | ForEach-Object {
            $base = $_.Name
            $DstDir = Join-Path $CORPUS_DIR "calgary-$base"
            New-Item -ItemType Directory -Force -Path $DstDir | Out-Null
            Copy-Item $_.FullName (Join-Path $DstDir "all.bin") -Force
            Write-Host "  calgary-${base}: $($_.Length) bytes"
        }
    } catch {
        Write-Warning "Calgary download failed: $_"
    }
}

# ============ CANTERBURY CORPUS ============
function Fetch-Canterbury {
    Write-Host "=== Fetching Canterbury Corpus ==="
    $url = "https://corpus.canterbury.ac.nz/resources/canterbury.zip"
    try {
        Invoke-WebRequest -Uri $url -OutFile "canterbury.zip" -UseBasicParsing
        Expand-Archive -Path "canterbury.zip" -DestinationPath "canterbury" -Force
        Get-ChildItem "canterbury" -File | ForEach-Object {
            $base = $_.Name
            $DstDir = Join-Path $CORPUS_DIR "canterbury-$base"
            New-Item -ItemType Directory -Force -Path $DstDir | Out-Null
            Copy-Item $_.FullName (Join-Path $DstDir "all.bin") -Force
            Write-Host "  canterbury-${base}: $($_.Length) bytes"
        }
    } catch {
        Write-Warning "Canterbury download failed: $_"
    }
}

# ============ LARGE CANTERBURY ============
function Fetch-LargeCanterbury {
    Write-Host "=== Fetching Large Canterbury Corpus ==="
    $url = "https://corpus.canterbury.ac.nz/resources/large.zip"
    try {
        Invoke-WebRequest -Uri $url -OutFile "large.zip" -UseBasicParsing
        Expand-Archive -Path "large.zip" -DestinationPath "large" -Force
        Get-ChildItem "large" -File | ForEach-Object {
            $base = $_.Name
            $DstDir = Join-Path $CORPUS_DIR "large-$base"
            New-Item -ItemType Directory -Force -Path $DstDir | Out-Null
            Copy-Item $_.FullName (Join-Path $DstDir "all.bin") -Force
            Write-Host "  large-${base}: $($_.Length) bytes"
        }
    } catch {
        Write-Warning "Large Canterbury download failed: $_"
    }
}

# ============ PROCEDURAL DATA ============
function Gen-Procedural {
    Write-Host "=== Generating procedural data ==="
    $genCode = @'
using System;
using System.IO;

class Gen {
    static ulong rng = 0x9e3779b97f4a7c15;
    static ulong Next() {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        return rng;
    }
    static void Main(string[] args) {
        string corpusDir = args[0];
        // Ensure all output directories exist
        foreach (var d in new[] { "proc-incomp", "proc-rep", "proc-periodic-short", "proc-periodic-med", "proc-periodic-long", "proc-json", "proc-xml", "proc-dna", "proc-delta", "proc-sparse" }) {
            Directory.CreateDirectory(Path.Combine(corpusDir, d));
        }
        
        // 1. Incompressible
        using (var f = new BufferedStream(File.Create(Path.Combine(corpusDir, "proc-incomp", "all.bin")))) {
            for (int i = 0; i < 200000; i++) f.WriteByte((byte)(Next() >> 56));
        }
        
        // 2. Repetitive with variable prefix
        using (var f = new BufferedStream(File.Create(Path.Combine(corpusDir, "proc-rep", "all.bin")))) {
            var baseBytes = System.Text.Encoding.ASCII.GetBytes("line 0: the quick brown fox jumps over the lazy dog\n");
            for (int i = 0; i < 50000; i++) {
                var prefix = System.Text.Encoding.ASCII.GetBytes($"line {i}: ");
                f.Write(prefix, 0, prefix.Length);
                f.Write(baseBytes, 0, baseBytes.Length);
            }
        }
        
        // 3. Short period
        using (var f = new BufferedStream(File.Create(Path.Combine(corpusDir, "proc-periodic-short", "all.bin")))) {
            var pat = System.Text.Encoding.ASCII.GetBytes("ABCDEFGHIJKLMNOPQRSTUVWXYZ");
            for (int i = 0; i < 100000; i++) f.Write(pat, 0, pat.Length);
        }
        
        // 4. Medium period (1KB)
        using (var f = new BufferedStream(File.Create(Path.Combine(corpusDir, "proc-periodic-med", "all.bin")))) {
            var pat = new byte[1024];
            for (int i = 0; i < 1024; i++) pat[i] = (byte)(i % 256);
            for (int i = 0; i < 2800; i++) f.Write(pat, 0, pat.Length);
        }
        
        // 5. Long period (64KB)
        using (var f = new BufferedStream(File.Create(Path.Combine(corpusDir, "proc-periodic-long", "all.bin")))) {
            var pat = new byte[65536];
            for (int i = 0; i < 65536; i++) pat[i] = (byte)(i % 256);
            for (int i = 0; i < 44; i++) f.Write(pat, 0, pat.Length);
        }
        
        // 6. JSON-like
        using (var f = new BufferedStream(File.Create(Path.Combine(corpusDir, "proc-json", "all.bin")))) {
            for (int i = 0; i < 10000; i++) {
                var obj = $"{{\"id\":{i},\"name\":\"item{i}\",\"value\":{i*7},\"tags\":[\"tag{i%100}\",\"tag{i%50}\"]}}\n";
                var bytes = System.Text.Encoding.ASCII.GetBytes(obj);
                f.Write(bytes, 0, bytes.Length);
            }
        }
        
        // 7. XML-like
        using (var f = new BufferedStream(File.Create(Path.Combine(corpusDir, "proc-xml", "all.bin")))) {
            for (int i = 0; i < 5000; i++) {
                var obj = $"<record id=\"{i}\"><name>item{i}</name><value>{i*13}</value></record>\n";
                var bytes = System.Text.Encoding.ASCII.GetBytes(obj);
                f.Write(bytes, 0, bytes.Length);
            }
        }
        
        // 8. DNA-like
        using (var f = new BufferedStream(File.Create(Path.Combine(corpusDir, "proc-dna", "all.bin")))) {
            var bases = "ACGT";
            var buf = new byte[1000000];
            for (int i = 0; i < buf.Length; i++) buf[i] = (byte)bases[(i * 7) % 4];
            f.Write(buf, 0, buf.Length);
        }
        
        // 9. Delta-coded smooth
        using (var f = new BufferedStream(File.Create(Path.Combine(corpusDir, "proc-delta", "all.bin")))) {
            short val = 0;
            for (int i = 0; i < 500000; i++) {
                val = (short)(val + (short)(Next() & 0xFF));
                f.Write(BitConverter.GetBytes(val), 0, 2);
            }
        }
        
        // 10. Sparse
        using (var f = new BufferedStream(File.Create(Path.Combine(corpusDir, "proc-sparse", "all.bin")))) {
            for (int i = 0; i < 2000000; i++) {
                byte v = ((Next() & 0xFFF) == 0) ? (byte)(Next() & 0xFF) : (byte)0;
                f.WriteByte(v);
            }
        }
    }
}
'@

    $genFile = Join-Path $WORK_DIR "Gen.cs"
    $genCode | Set-Content $genFile
    
    try {
        # Try to compile with csc (Visual Studio) or dotnet
        if (Get-Command csc -ErrorAction SilentlyContinue) {
            csc /nologo /out:"$WORK_DIR/gen.exe" $genFile 2>$null
            & "$WORK_DIR/gen.exe" $CORPUS_DIR
        } elseif (Get-Command dotnet -ErrorAction SilentlyContinue) {
            # Create a minimal project
            $projDir = Join-Path $WORK_DIR "GenProj"
            New-Item -ItemType Directory -Force -Path $projDir | Out-Null
            Move-Item $genFile (Join-Path $projDir "Program.cs") -Force
            $proj = @"
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <OutputType>Exe</OutputType>
    <TargetFramework>net8.0</TargetFramework>
  </PropertyGroup>
</Project>
"@
            $proj | Set-Content (Join-Path $projDir "GenProj.csproj")
            dotnet build $projDir -c Release -v q 2>$null
            & (Join-Path $projDir "bin/Release/net8.0/GenProj.exe") $CORPUS_DIR
        } else {
            Write-Warning "No C# compiler found for procedural generation"
        }
        Write-Host "  Procedural corpora generated"
    } catch {
        Write-Warning "Procedural generation failed: $_"
    }
}

# ============ MAIN ============
Write-Host "Fetching standard compression corpora..."
New-Item -ItemType Directory -Force -Path $CORPUS_DIR | Out-Null

Fetch-Silesia
Fetch-Enwik8
Fetch-Calgary
Fetch-Canterbury
Fetch-LargeCanterbury
Gen-Procedural

Write-Host ""
Write-Host "=== Summary ==="
Get-ChildItem $CORPUS_DIR -Recurse -Filter "all.bin" -File | ForEach-Object {
    "{0, -30} {1,12:N0} bytes" -f $_.FullName.Replace($CORPUS_DIR + "\", ""), $_.Length
}

# Cleanup
Remove-Item -Recurse -Force -Path $WORK_DIR -ErrorAction SilentlyContinue
Write-Host "Done."