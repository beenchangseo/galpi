// A decoy annotation processor. measure/truth-java.sh puts it on the truth tool's class path.
// If javac loads it, /shim/processed appears and the script fails.
// If the truth tool forgets -proc:none, javac finds and runs the processors held by jars on the class path. That would execute downloaded code.
import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Set;
import javax.annotation.processing.AbstractProcessor;
import javax.annotation.processing.RoundEnvironment;
import javax.annotation.processing.SupportedAnnotationTypes;
import javax.lang.model.element.TypeElement;

@SupportedAnnotationTypes("*")
public final class Canary extends AbstractProcessor {
    public Canary() throws IOException {
        Files.writeString(Path.of("/shim/processed"), "");
    }

    @Override
    public boolean process(Set<? extends TypeElement> annotations, RoundEnvironment round) {
        return false;
    }
}
