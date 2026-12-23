using System.Reflection.Metadata;
using System.Reflection.Metadata.Ecma335;
using Microsoft.Diagnostics.Tracing.Etlx;

// Read only explicit input copies. Never follow module, PDB, source or
// SourceLink paths from a recording.
internal sealed class PortableSymbols : IDisposable
{
    readonly Dictionary<Guid, MetadataReaderProvider> readers = new();
    readonly HashSet<Guid> ambiguous = new();
    readonly List<string> warnings = new();
    readonly List<object> inputs = new();
    int matched;

    public void Open(string path)
    {
        MetadataReaderProvider? provider = null;
        try
        {
            using var file = File.OpenRead(path);
            provider = MetadataReaderProvider.FromPortablePdbStream(file, MetadataStreamOptions.PrefetchMetadata);
            var header = provider.GetMetadataReader().DebugMetadataHeader
                ?? throw new BadImageFormatException("missing portable PDB header");
            var id = new BlobContentId(header.Id);
            inputs.Add(new { file = Path.GetFileName(path), id = id.Guid, stamp = id.Stamp });
            if (id.Guid == Guid.Empty || !readers.TryAdd(id.Guid, provider))
            {
                ambiguous.Add(id.Guid);
                warnings.Add($"ambiguous portable PDB {id.Guid}");
            }
            else provider = null; // owned by readers
        }
        catch (BadImageFormatException)
        {
            warnings.Add($"unsupported portable PDB {Path.GetFileName(path)}");
        }
        finally { provider?.Dispose(); }
    }

    public (string? file, int? line, int? column) Lookup(TraceCodeAddress address)
    {
        var module = address.ModuleFile;
        if (module == null || module.PdbAge != 1 || ambiguous.Contains(module.PdbSignature)
            || !readers.TryGetValue(module.PdbSignature, out var provider)
            || address.Method?.MethodToken is not int token || (token >> 24) != 6 || address.ILOffset < 0)
            return default;
        try
        {
            var reader = provider.GetMetadataReader();
            var row = token & 0xffffff;
            if (row == 0 || row > reader.MethodDebugInformation.Count) return default;
            var method = reader.GetMethodDebugInformation(MetadataTokens.MethodDebugInformationHandle(row));
            SequencePoint? point = null;
            foreach (var candidate in method.GetSequencePoints())
            {
                if (candidate.Offset > address.ILOffset) break;
                point = candidate;
            }
            if (point is not { IsHidden: false } hit || hit.Document.IsNil) return default;
            var file = reader.GetString(reader.GetDocument(hit.Document).Name);
            if (file.Length == 0 || hit.StartLine <= 0) return default;
            matched++;
            return (file, hit.StartLine, hit.StartColumn);
        }
        catch (BadImageFormatException)
        {
            if (ambiguous.Add(module.PdbSignature)) warnings.Add($"invalid sequence points {module.PdbSignature}");
            return default;
        }
    }

    public object Binding => new { matched_pdb = matched > 0, resolved_frames = matched, inputs, warnings };
    public void Dispose()
    {
        foreach (var reader in readers.Values) reader.Dispose();
    }
}
