// 미끼 어노테이션 처리기다. measure/truth-java.sh 가 정답 도구의 클래스 경로에 놓는다.
// javac 가 이것을 올리면 /shim/processed 가 생기고 스크립트가 실패한다.
// 정답 도구가 -proc:none 을 빠뜨리면 javac 는 클래스 경로의 jar 가 가진 처리기를 찾아 돌린다. 내려받은 코드를 실행하는 일이다.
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
